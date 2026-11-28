//! `manifest(bytes)` over the 7 pages the manifest probe received 2026-11-28 (architecture.md
//! section 12.10), each committed as SEC served it, and over pages cut from them. Every expected
//! value below is the probe record's.

use filing_contract::{manifest, Document, FormerName, Manifest, Refusal};

const ALPHATIME: &str = include_str!("fixtures/10-k_alphatime.html");
const BITMINE: &str = include_str!("fixtures/10-k_bitmine.html");
const BRIGHTVIEW: &str = include_str!("fixtures/10-k_brightview.html");
const ESMART: &str = include_str!("fixtures/10-k_esmart.html");
const FASTLY: &str = include_str!("fixtures/10-ka_fastly.html");
const SOLESENCE: &str = include_str!("fixtures/10-ka_solesence.html");
const COMBINED: &str = include_str!("fixtures/10-q_combined.html");

fn read(page: &str) -> Result<Manifest, Refusal> {
    manifest(page.as_bytes())
}

fn former(name: &str, date: &str) -> FormerName {
    FormerName {
        name: name.to_owned(),
        date_changed: date.to_owned(),
    }
}

/// Every field of one page, its filer and its first and last entry. Mutations 2026-11-28, each
/// red here: a header field read from the next line; the last entry dropped; a former name's
/// date read from its name's line.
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
/// and a page whose comment holds no SEC header. Mutation 2026-11-28, such a body read as a
/// manifest of no field: red here.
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
/// here: the accession's shape not checked; a missing filer block read as a filing of no filer;
/// an entry without a file name kept; a list with no end read whole.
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
