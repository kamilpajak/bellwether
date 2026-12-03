//! `manifest(bytes)` over the 7 pages the manifest probe received 2026-11-28 and the 2 the second
//! 40-F probe received 2026-11-30 (architecture.md section 12.10), each committed as SEC served
//! it, and over pages cut from them. Every expected value below is the probe record's.

use filing_contract::{manifest, Document, FormerName, Manifest, Refusal};

const ALPHATIME: &str = include_str!("fixtures/10-k_alphatime.html");
const BITMINE: &str = include_str!("fixtures/10-k_bitmine.html");
const BRIGHTVIEW: &str = include_str!("fixtures/10-k_brightview.html");
const ESMART: &str = include_str!("fixtures/10-k_esmart.html");
const FASTLY: &str = include_str!("fixtures/10-ka_fastly.html");
const SOLESENCE: &str = include_str!("fixtures/10-ka_solesence.html");
const COMBINED: &str = include_str!("fixtures/10-q_combined.html");
const AGNICO_40F: &str = include_str!("fixtures/40-f_agnico.html");
const QUARTZ_20F: &str = include_str!("fixtures/20-f_quartz.html");

fn read(page: &str) -> Result<Manifest, Refusal> {
    manifest(page.as_bytes())
}

fn former(name: &str, date: &str) -> FormerName {
    FormerName {
        name: name.to_owned(),
        date_changed: date.to_owned(),
    }
}

/// Every field of one page, its filer and its first and last entry. Mutation 2026-11-28, the
/// last entry dropped: red here.
#[test]
fn a_manifest_reads_its_header_fields_filers_and_typed_document_list() {
    let read = read(FASTLY);
    let shape = read.as_ref().map(|page| {
        (
            page.accession.as_str(),
            page.form.as_str(),
            page.period.as_deref(),
            page.filed.as_str(),
            page.acceptance.as_deref(),
            page.filers.len(),
            page.documents.len(),
            page.documents.first().cloned(),
            page.documents.last().cloned(),
        )
    });
    let filer = read.as_ref().ok().and_then(|page| page.filers.first());
    assert_eq!(
        shape,
        Ok((
            "0001517413-26-000357",
            "10-K/A",
            Some("20251231"),
            "20261110",
            Some("20261110172801"),
            1,
            13,
            Some(Document {
                kind: "10-K/A".to_owned(),
                sequence: 1,
                file: "fsly-20251231.htm".to_owned(),
            }),
            Some(Document {
                kind: "XML".to_owned(),
                sequence: 16,
                file: "fsly-20251231_htm.xml".to_owned(),
            }),
        ))
    );
    assert_eq!(
        filer.map(|filer| (
            filer.cik.as_str(),
            filer.name.as_str(),
            filer.sic.as_deref(),
            filer.state_of_incorporation.as_deref(),
            filer.former_names.clone(),
        )),
        Some((
            "1517413",
            "Fastly, Inc.",
            Some("7372"),
            Some("DE"),
            vec![former("Skycache, Inc.(DE)", "20110405")],
        ))
    );
}

/// The probe's table for each page: header, filer and list, read whole. Page 5's business
/// address holds no `STATE`, and its mail address's `PA` is not read as anything.
#[test]
fn every_measured_page_reads_as_the_probe_recorded_it() {
    type Row = (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        usize,
        usize,
        u32,
        &'static str,
    );
    let pages: [(&str, Row); 7] = [
        (
            ALPHATIME,
            (
                "0001493152-26-050839",
                "10-K",
                "20251231",
                "20261109215601",
                "1889106",
                "6770",
                "E9",
                0,
                52,
                55,
                "form10-k.htm",
            ),
        ),
        (
            BITMINE,
            (
                "0001628280-26-072846",
                "10-K",
                "20260831",
                "20261110172339",
                "1829311",
                "6199",
                "DE",
                1,
                92,
                96,
                "bmnr-20260831.htm",
            ),
        ),
        (
            BRIGHTVIEW,
            (
                "0001193125-26-455474",
                "10-K",
                "20260930",
                "20261110161259",
                "1734713",
                "0700",
                "DE",
                0,
                108,
                112,
                "bv-20260930.htm",
            ),
        ),
        (
            ESMART,
            (
                "0001995920-26-000017",
                "10-K",
                "20260831",
                "20261110162534",
                "1995920",
                "7371",
                "NV",
                0,
                39,
                43,
                "esmart_10k2026.htm",
            ),
        ),
        (
            FASTLY,
            (
                "0001517413-26-000357",
                "10-K/A",
                "20251231",
                "20261110172801",
                "1517413",
                "7372",
                "DE",
                1,
                13,
                16,
                "fsly-20251231.htm",
            ),
        ),
        (
            SOLESENCE,
            (
                "0001999371-26-025091",
                "10-K/A",
                "20241231",
                "20261110163543",
                "883107",
                "2844",
                "DE",
                2,
                87,
                91,
                "solesence-10ka_123124.htm",
            ),
        ),
        (
            COMBINED,
            (
                "0002030772-26-000037",
                "10-Q",
                "20260930",
                "20261110172436",
                "2030772",
                "6282",
                "DE",
                0,
                92,
                96,
                "bxinfra-20260930.htm",
            ),
        ),
    ];
    for (page, expected) in pages {
        let read = read(page).map(|page| {
            let filer = page.filers.first().cloned();
            let typed: Vec<&Document> = page
                .documents
                .iter()
                .filter(|entry| entry.kind == page.form)
                .collect();
            (
                page.accession.clone(),
                page.form.clone(),
                page.period.clone().unwrap_or_default(),
                page.acceptance.clone().unwrap_or_default(),
                filer.as_ref().map(|f| f.cik.clone()).unwrap_or_default(),
                filer
                    .as_ref()
                    .and_then(|f| f.sic.clone())
                    .unwrap_or_default(),
                filer
                    .as_ref()
                    .and_then(|f| f.state_of_incorporation.clone())
                    .unwrap_or_default(),
                filer.as_ref().map_or(0, |f| f.former_names.len()),
                page.documents.len(),
                page.documents
                    .iter()
                    .map(|entry| entry.sequence)
                    .max()
                    .unwrap_or(0),
                match typed.as_slice() {
                    [primary] if primary.sequence == 1 => primary.file.clone(),
                    _ => String::new(),
                },
            )
        });
        let (accession, form, period, acceptance, cik, sic, state, formers, entries, high, file) =
            expected;
        assert_eq!(
            read,
            Ok((
                accession.to_owned(),
                form.to_owned(),
                period.to_owned(),
                acceptance.to_owned(),
                cik.to_owned(),
                sic.to_owned(),
                state.to_owned(),
                formers,
                entries,
                high,
                file.to_owned(),
            )),
            "{accession}"
        );
    }
}

/// Former names in page order, newest first on the one page holding two.
#[test]
fn former_names_keep_the_pages_order_and_their_dates() {
    let formers = |page: &str| {
        read(page)
            .ok()
            .and_then(|page| page.filers.first().map(|filer| filer.former_names.clone()))
    };
    assert_eq!(
        (formers(SOLESENCE), formers(BITMINE)),
        (
            Some(vec![
                former("NANOPHASE TECHNOLOGIES Corp", "20160208"),
                former("NANOPHASE TECHNOLOGIES CORPORATION", "19970305"),
            ]),
            Some(vec![former("Sandy Springs Holdings, Inc.", "20201021")]),
        )
    );
}

/// The one combined filing read: one filer per `FILER` block, one shared list. Mutation
/// 2026-11-28, the second block dropped: red here.
#[test]
fn a_combined_filing_reads_one_filer_per_block() {
    let read = read(COMBINED).map(|page| {
        (
            page.filers
                .iter()
                .map(|filer| filer.cik.clone())
                .collect::<Vec<_>>(),
            page.documents.len(),
        )
    });
    assert_eq!(
        read,
        Ok((vec!["2030772".to_owned(), "2050229".to_owned()], 92))
    );
}

/// The second 40-F probe's two pages (2026-11-30, architecture.md section 12.10): every entry
/// that is not XBRL, a graphic or a generated page, as the probe recorded it. Mutation
/// 2026-11-30, `EX-13.2` renamed `EX-14.2` in the 20-F page: red here.
#[test]
fn the_40f_and_20f_pages_read_as_the_second_40f_probe_recorded_them() {
    fn listed(page: &str) -> Result<(String, String, String, usize, Vec<Document>), Refusal> {
        read(page).map(|page| {
            let shown = page
                .documents
                .iter()
                .filter(|entry| {
                    !entry.kind.starts_with("EX-101.")
                        && !["GRAPHIC", "XML", "JSON", "ZIP"].contains(&entry.kind.as_str())
                })
                .cloned()
                .collect();
            (
                page.accession,
                page.form,
                page.filers
                    .iter()
                    .map(|filer| filer.cik.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
                page.documents.len(),
                shown,
            )
        })
    }
    fn entry(kind: &str, sequence: u32, file: &str) -> Document {
        Document {
            kind: kind.to_owned(),
            sequence,
            file: file.to_owned(),
        }
    }
    let mut agnico = vec![
        entry("40-F", 1, "aem-20251231x40f.htm"),
        entry("EX-97", 2, "aem-20251231xex97.htm"),
    ];
    agnico.extend((1..=13).map(|n| {
        entry(
            &format!("EX-99.{n}"),
            n + 2,
            &format!("aem-20251231xex99d{n}.htm"),
        )
    }));
    let quartz = vec![
        entry("20-F", 1, "qzm_20f.htm"),
        entry("EX-12.1", 2, "qzm_ex121.htm"),
        entry("EX-12.2", 3, "qzm_ex122.htm"),
        entry("EX-13.1", 4, "qzm_ex131.htm"),
        entry("EX-13.2", 5, "qzm_ex132.htm"),
        entry("EX-99.1", 6, "qzm_ex991.htm"),
        entry("EX-99.2", 7, "qzm_ex992.htm"),
    ];
    let read = [listed(AGNICO_40F), listed(QUARTZ_20F)];
    assert_eq!(
        read,
        [
            Ok((
                "0001104659-26-032153".to_owned(),
                "40-F".to_owned(),
                "2809".to_owned(),
                179,
                agnico,
            )),
            Ok((
                "0001654954-26-010179".to_owned(),
                "20-F".to_owned(),
                "811522".to_owned(),
                103,
                quartz,
            )),
        ]
    );
}

/// The list is read from `<PRE>` alone: a page whose `<PRE>` holds no entry is refused, never an
/// empty filing. Mutation 2026-11-28, the refusal replaced by an empty list: red here.
#[test]
fn a_page_with_no_document_list_is_refused_by_name() {
    let no_pre = FASTLY.replace("<PRE>", "<DIV>");
    let header_only = match FASTLY.split_once("&lt;DOCUMENT&gt;") {
        Some((head, _)) => format!("{head}&lt;/SEC-DOCUMENT&gt;</PRE></BODY></HTML>"),
        None => String::new(),
    };
    let refused = [no_pre, header_only].map(|page| read(&page).err().map(|why| why.name()));
    assert_eq!(refused, [Some("no_document_list"); 2]);
}

/// A body that is no manifest: S3's `AccessDenied` 403 body (section 12.2's shape), an empty body,
/// and a page whose comment holds no SEC header. Mutation 2026-11-28, a page with no header
/// read as an empty header: red here.
#[test]
fn a_page_that_is_no_manifest_is_refused_by_name() {
    let pages = [
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>".to_owned(),
        String::new(),
        FASTLY.replace("<SEC-HEADER>", "<HEADER>"),
    ];
    let refused = pages.map(|page| read(&page).err().map(|why| why.name()));
    assert_eq!(refused, [Some("not_a_manifest"); 3]);
}

/// Each way a header or an entry is not whole is a named refusal. Mutations 2026-11-28, each red
/// here: the accession's shape not checked; a header with no filer block read as a filing of
/// none; a list with no end read whole; a field twice in one filer block allowed; the shape of
/// `PERIOD`, of `DATE-CHANGED` and of a CIK's width unchecked; an entry field twice allowed; a
/// sequence's digits unchecked; the header read outside the HTML comment; an empty entry type
/// allowed.
#[test]
fn each_unreadable_header_or_entry_is_refused_by_name() {
    let cases = [
        (
            FASTLY.replace("<ACCESSION-NUMBER>0001517413-26-000357\n", ""),
            "header_field_missing",
        ),
        (
            FASTLY.replace(
                "<ACCESSION-NUMBER>0001517413-26-000357",
                "<ACCESSION-NUMBER>0001517413-26-357",
            ),
            "header_field_unreadable",
        ),
        (
            FASTLY.replace("<FILING-DATE>20261110", "<FILING-DATE>2026111"),
            "header_field_unreadable",
        ),
        (
            FASTLY.replace("<PERIOD>20251231", "<PERIOD>20251231\n<PERIOD>20251231"),
            "header_field_unreadable",
        ),
        (
            FASTLY.replace("<CIK>0001517413", "<CIK>00015174X3"),
            "header_field_unreadable",
        ),
        (
            FASTLY.replace("<CIK>0001517413\n", ""),
            "header_field_missing",
        ),
        (
            FASTLY.replace("<DATE-CHANGED>20110405\n", ""),
            "header_field_missing",
        ),
        (
            FASTLY.replace("<FILER>\n", "<FILER>\n<FILER>\n"),
            "header_unreadable",
        ),
        (
            FASTLY.replacen("</SEC-HEADER>\n", "", 1),
            "header_unreadable",
        ),
        (
            FASTLY.replace("<STATE>CA\n", "STATE CA\n"),
            "header_unreadable",
        ),
        (
            FASTLY.replace("</COMPANY-DATA>\n", "</FILING-VALUES>\n"),
            "header_unreadable",
        ),
        (
            FASTLY.replace("<FILER>\n", "").replace("</FILER>\n", ""),
            "no_filer",
        ),
        (
            FASTLY.replacen("&lt;FILENAME&gt;fsly-20251231.htm\n", "", 1),
            "document_unreadable",
        ),
        (
            FASTLY.replacen("&lt;SEQUENCE&gt;1\n", "&lt;SEQUENCE&gt;one\n", 1),
            "document_unreadable",
        ),
        (
            FASTLY.replacen("&lt;/DOCUMENT&gt;\n", "", 1),
            "document_unreadable",
        ),
        (
            FASTLY.replace("&lt;/SEC-DOCUMENT&gt;", ""),
            "document_unreadable",
        ),
        (
            FASTLY.replacen("<CIK>0001517413\n", "<CIK>0001517413\n<CIK>0000883107\n", 1),
            "header_unreadable",
        ),
        (
            FASTLY.replacen("<PERIOD>20251231", "<PERIOD>2025123", 1),
            "header_field_unreadable",
        ),
        (
            FASTLY.replacen("<CIK>0001517413", "<CIK>00015174130", 1),
            "header_field_unreadable",
        ),
        (
            FASTLY.replacen("<DATE-CHANGED>20110405", "<DATE-CHANGED>2011045", 1),
            "header_field_unreadable",
        ),
        (
            FASTLY.replacen(
                "&lt;FILENAME&gt;fsly-20251231.htm\n",
                "&lt;FILENAME&gt;fsly-20251231.htm\n&lt;FILENAME&gt;other.htm\n",
                1,
            ),
            "document_unreadable",
        ),
        (
            FASTLY.replacen("&lt;SEQUENCE&gt;1\n", "&lt;SEQUENCE&gt;+1\n", 1),
            "document_unreadable",
        ),
        (FASTLY.replacen("<!--", "<x>", 1), "not_a_manifest"),
        (
            FASTLY.replacen("&lt;TYPE&gt;EX-31.1\n", "&lt;TYPE&gt;\n", 1),
            "document_unreadable",
        ),
    ];
    let read: Vec<(usize, Option<&str>)> = cases
        .iter()
        .enumerate()
        .map(|(at, (page, _))| (at, read(page).err().map(|why| why.name())))
        .collect();
    let expected: Vec<(usize, Option<&str>)> = cases
        .iter()
        .enumerate()
        .map(|(at, (_, name))| (at, Some(*name)))
        .collect();
    assert_eq!(read, expected);
}

/// A page with no acceptance reads `None`, so the caller dates the filing by its day; the list's
/// values are unescaped, the header's are read as written.
#[test]
fn an_absent_acceptance_reads_none_and_list_values_are_unescaped() {
    let read = read(
        &FASTLY
            .replace("<ACCEPTANCE-DATETIME>20261110172801\n", "")
            .replace(
                "<CONFORMED-NAME>Fastly, Inc.",
                "<CONFORMED-NAME>Fastly & Co.",
            )
            .replacen("fsly-20251231.htm\n", "fsly&amp;20251231.htm\n", 1),
    )
    .map(|page| {
        (
            page.acceptance,
            page.filers.first().map(|filer| filer.name.clone()),
            page.documents.first().map(|entry| entry.file.clone()),
        )
    });
    assert_eq!(
        read,
        Ok((
            None,
            Some("Fastly & Co.".to_owned()),
            Some("fsly&20251231.htm".to_owned())
        ))
    );
}

/// `&amp;` is unescaped last, so `&amp;lt;` reads `&lt;` and not `<`. Mutation 2026-11-28,
/// `&amp;` replaced first: red here.
#[test]
fn an_escaped_entity_in_a_file_name_is_unescaped_once() {
    let page = FASTLY.replacen("fsly-20251231.htm\n", "a&amp;lt;b.htm\n", 1);
    let file = read(&page).map(|page| page.documents.first().map(|entry| entry.file.clone()));
    assert_eq!(file, Ok(Some("a&lt;b.htm".to_owned())));
}

/// A byte that is not UTF-8 refuses the page, never a name read with U+FFFD in it. Before
/// 2026-11-28 `0xE9` in a company name read `Fastly S\u{FFFD}A`.
#[test]
fn a_page_holding_a_byte_that_is_not_utf8_is_refused() {
    let mut page = FASTLY
        .replacen("Fastly, Inc.", "Fastly S\u{1}A", 1)
        .into_bytes();
    if let Some(at) = page.iter().position(|byte| *byte == 1) {
        page[at] = 0xE9;
    }
    assert_eq!(
        manifest(&page).err().map(|why| why.name()),
        Some("page_not_utf8")
    );
}

/// Row R6: a required value that is empty is refused, never stored as a name or a form; an
/// optional one that is empty reads `None`, never `Some("")`. Before 2026-11-28 each read as
/// the empty string.
#[test]
fn an_empty_required_value_is_refused_and_an_empty_optional_one_reads_none() {
    let refused = [
        FASTLY.replacen("<TYPE>10-K/A", "<TYPE>", 1),
        FASTLY.replacen("<CONFORMED-NAME>Fastly, Inc.", "<CONFORMED-NAME>", 1),
        FASTLY.replacen(
            "<FORMER-CONFORMED-NAME>Skycache, Inc.(DE)",
            "<FORMER-CONFORMED-NAME>",
            1,
        ),
    ]
    .map(|page| read(&page).err().map(|why| why.name()));
    let empty = FASTLY
        .replacen("<PERIOD>20251231", "<PERIOD>", 1)
        .replacen(
            "<ACCEPTANCE-DATETIME>20261110172801",
            "<ACCEPTANCE-DATETIME>",
            1,
        )
        .replacen("<ASSIGNED-SIC>7372", "<ASSIGNED-SIC>", 1)
        .replacen("<STATE-OF-INCORPORATION>DE", "<STATE-OF-INCORPORATION>", 1);
    let absent = read(&empty).map(|page| {
        let filer = page.filers.first().cloned();
        (
            page.period,
            page.acceptance,
            filer.as_ref().and_then(|filer| filer.sic.clone()),
            filer.and_then(|filer| filer.state_of_incorporation),
        )
    });
    assert_eq!(
        (refused, absent),
        (
            [Some("header_field_unreadable"); 3],
            Ok((None, None, None, None))
        )
    );
}

/// An entry's file name is one path segment, as the archive url it names ends in one: a
/// separator, `..`, markup or whitespace is refused. Before 2026-11-28 `../../../x.htm` read as
/// a primary document.
#[test]
fn a_file_name_that_is_not_one_path_segment_is_refused() {
    let named = |file: &str| {
        FASTLY.replacen(
            "&lt;FILENAME&gt;fsly-20251231.htm",
            &format!("&lt;FILENAME&gt;{file}"),
            1,
        )
    };
    let refused = [
        named("../../../x.htm"),
        named("a/b.htm"),
        named(".."),
        named("<a href=\"x\">fsly-20251231.htm</a>"),
        named("fsly 20251231.htm"),
    ]
    .map(|page| read(&page).err().map(|why| why.name()));
    assert_eq!(refused, [Some("document_unreadable"); 5]);
}

/// One CIK in two `FILER` blocks, and one sequence or one file in two entries, are refused, never
/// two rows of one filer or one document. Before 2026-11-28 each read whole.
#[test]
fn a_filer_or_an_entry_stated_twice_is_refused() {
    let (start, end) = (
        COMBINED.find("<FILER>").unwrap_or_default(),
        COMBINED
            .find("</FILER>")
            .map_or(0, |at| at + "</FILER>\n".len()),
    );
    let block = COMBINED.get(start..end).unwrap_or_default();
    let twice = COMBINED.replacen(block, &format!("{block}{block}"), 1);
    let entry = "&lt;DOCUMENT&gt;\n&lt;TYPE&gt;EX-99\n&lt;SEQUENCE&gt;99\n&lt;FILENAME&gt;fsly-20251231.htm\n&lt;/DOCUMENT&gt;\n&lt;/SEC-DOCUMENT&gt;";
    let pages = [
        twice,
        FASTLY.replacen("&lt;SEQUENCE&gt;2\n", "&lt;SEQUENCE&gt;1\n", 1),
        FASTLY.replacen("&lt;/SEC-DOCUMENT&gt;", entry, 1),
    ];
    let refused = pages.map(|page| read(&page).err().map(|why| why.name()));
    assert_eq!(
        (block.is_empty(), refused),
        (
            false,
            [
                Some("header_unreadable"),
                Some("document_unreadable"),
                Some("document_unreadable")
            ]
        )
    );
}
