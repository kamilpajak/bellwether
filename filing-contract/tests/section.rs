//! The section cut over synthetic documents (architecture.md section 12.4): no filing text enters
//! the repository, so every document here is built from the shapes probe 1 named (§12.10): a
//! linked contents list, a contents list with page numbers and no links, a cross-reference.

use filing_contract::section::{
    methods, normalized, render, section, Method, Outcome, Refusal, Rules, MIN_WORDS,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SECTION_WORDS: usize = 300;

/// `count` words, `<prefix>0 <prefix>1 …`, in paragraphs of 50.
fn prose(prefix: &str, count: usize) -> String {
    let words: Vec<String> = (0..count).map(|at| format!("{prefix}{at}")).collect();
    words
        .chunks(50)
        .map(|chunk| format!("<p>{}</p>\n", chunk.join(" ")))
        .collect()
}

const ITEMS: [(&str, &str, &str); 6] = [
    ("i1", "1.", "Business"),
    ("i1a", "1A.", "Risk Factors"),
    ("i1b", "1B.", "Unresolved Staff Comments"),
    ("i2", "2.", "Properties"),
    ("i3", "3.", "Legal Proceedings"),
    ("i7", "7.", "Management's Discussion and Analysis"),
];

/// A contents table: each row the item, its title and a page number, linked when `linked`.
fn contents(linked: bool) -> String {
    let rows: String = ITEMS
        .iter()
        .enumerate()
        .map(|(page, (id, number, title))| {
            let cell = |text: &str| {
                if linked {
                    format!("<a href=\"#{id}\">{text}</a>")
                } else {
                    text.to_owned()
                }
            };
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td></tr>\n",
                cell(&format!("Item {number}")),
                cell(title),
                page * 4 + 3
            )
        })
        .collect();
    format!("<p>TABLE OF CONTENTS</p><table>\n{rows}</table>\n")
}

/// Each item's heading inside an anchored `div`, the business section holding `business` words.
fn body(business: usize) -> String {
    ITEMS
        .iter()
        .map(|(id, number, title)| {
            let words = if *id == "i1" { business } else { 120 };
            format!(
                "<div id=\"{id}\"><p><b>Item&nbsp;{number} {title}</b></p></div>\n{}",
                prose(id, words)
            )
        })
        .collect()
}

fn ten_k(linked: bool, business: usize) -> String {
    format!(
        "<html><head><title>10-K</title><style>p {{ margin: 0 }}</style></head><body>\n<p>FORM 10-K</p>\n{}<p>PART I</p>\n{}</body></html>\n",
        contents(linked),
        body(business)
    )
}

fn rules() -> Result<Rules, Box<dyn std::error::Error>> {
    Ok(Rules::committed().map_err(|why| why.to_string())?)
}

fn at(document: &str, needle: &str) -> Option<usize> {
    document.find(needle)
}

fn refusal(outcome: &Outcome) -> Option<(Refusal, Option<Method>)> {
    match outcome {
        Outcome::Refused { refusal, method } => Some((*refusal, *method)),
        Outcome::Cut(_) => None,
    }
}

#[test]
fn a_linked_contents_list_cuts_from_the_anchored_heading_to_the_next_entrys_heading() -> TestResult
{
    let document = ten_k(true, SECTION_WORDS);
    let Outcome::Cut(cut) = section(document.as_bytes(), "10-K", false, &rules()?) else {
        return Err("no cut".into());
    };
    assert_eq!(
        (
            cut.span.method,
            Some(cut.span.start),
            Some(cut.span.end),
            cut.words
        ),
        (
            Method::ContentsAnchor,
            at(&document, "Item&nbsp;1. Business"),
            at(&document, "Item&nbsp;1A. Risk"),
            SECTION_WORDS + 3
        )
    );
    Ok(())
}

/// Probe 1's failure: 33 of 40 regex cuts started at a contents line (§12.10). With no links,
/// the rows that carry a page number, and a run of five or more item lines, are contents lines.
#[test]
fn with_no_links_the_heading_rule_skips_the_contents_lines_and_cuts_the_one_heading() -> TestResult
{
    let document = ten_k(false, SECTION_WORDS);
    let Outcome::Cut(cut) = section(document.as_bytes(), "10-K", false, &rules()?) else {
        return Err("no cut".into());
    };
    assert_eq!(
        (cut.span.method, Some(cut.span.start), Some(cut.span.end)),
        (
            Method::Heading,
            at(&document, "Item&nbsp;1. Business"),
            at(&document, "Item&nbsp;1A. Risk")
        )
    );
    Ok(())
}

/// A heading line followed by a page-number line, five lines in a row: each a contents line.
#[test]
fn a_contents_list_of_lines_each_followed_by_its_page_is_skipped() -> TestResult {
    let lines: String = ITEMS
        .iter()
        .map(|(_, number, title)| format!("<p>Item {number} {title}</p><p>7</p>\n"))
        .collect();
    let document = format!(
        "<html><body>{lines}<p>PART I</p><p>Item 1. Business</p>{}<p>Item 1A. Risk Factors</p>{}</body></html>",
        prose("b", SECTION_WORDS),
        prose("r", 400)
    );
    let outcome = section(document.as_bytes(), "10-K", false, &rules()?);
    let start = match &outcome {
        Outcome::Cut(cut) => Some(cut.span.start),
        Outcome::Refused { .. } => None,
    };
    assert_eq!(start, document.rfind("Item 1. Business"));
    Ok(())
}

/// §8 row FV6: the text is not stored; it is rendered again from the bytes and the span, under
/// each method.
#[test]
fn the_rendered_text_matches_the_recorded_digest() -> TestResult {
    let rules = rules()?;
    let mut read = Vec::new();
    for linked in [true, false] {
        let document = ten_k(linked, SECTION_WORDS);
        let Outcome::Cut(cut) = section(document.as_bytes(), "10-K", false, &rules) else {
            return Err("no cut".into());
        };
        let rendered = render(document.as_bytes(), cut.span.start, cut.span.end)
            .map_err(|why| format!("{why:?}"))?;
        let digest = canon::FileDigest::of(rendered.as_bytes()).hex().to_owned();
        read.push((
            digest == cut.text_sha256,
            rendered.len() == cut.text_bytes,
            rendered.starts_with("Item 1. Business\ni10"),
        ));
    }
    assert_eq!(read, vec![(true, true, true), (true, true, true)]);
    Ok(())
}

/// §8 row FV6: a section under 150 words is a named refusal, with the method that placed it,
/// never an empty or short section.
#[test]
fn a_refused_cut_is_never_an_empty_section() -> TestResult {
    let rules = rules()?;
    let short = ten_k(true, 20);
    let pointer = short.replace("i10 ", "incorporated by reference ");
    assert_eq!(
        [&short, &pointer].map(|document| refusal(&section(
            document.as_bytes(),
            "10-K",
            false,
            &rules
        ))),
        [
            Some((Refusal::TooShort, Some(Method::ContentsAnchor))),
            Some((
                Refusal::IncorporatedByReference,
                Some(Method::ContentsAnchor)
            ))
        ]
    );
    Ok(())
}

/// §8 row FV6.
#[test]
fn a_document_with_no_item_heading_is_refused_by_name() -> TestResult {
    let document = format!("<html><body>{}</body></html>", prose("w", 500));
    assert_eq!(
        refusal(&section(document.as_bytes(), "10-K", false, &rules()?)),
        Some((Refusal::HeadingNotFound, None))
    );
    Ok(())
}

#[test]
fn two_headings_with_no_contents_link_are_an_ambiguous_start() -> TestResult {
    let document = format!(
        "<html><body><p>Item 1. Business</p>{}<p>Item 1. Business</p>{}<p>Item 2. Properties</p></body></html>",
        prose("a", 200),
        prose("b", 200)
    );
    assert_eq!(
        refusal(&section(document.as_bytes(), "10-K", false, &rules()?)),
        Some((Refusal::AmbiguousStart, None))
    );
    Ok(())
}

/// A heading in quotation marks is a cross-reference, never a candidate.
#[test]
fn a_quoted_heading_is_no_candidate() -> TestResult {
    let document = format!(
        "<html><body><p>\u{201c}Item 1. Business\u{201d}</p>{}<p>Item 1. Business</p>{}<p>Item 2. Properties</p></body></html>",
        prose("a", 200),
        prose("b", 200)
    );
    let start = match section(document.as_bytes(), "10-K", false, &rules()?) {
        Outcome::Cut(cut) => Some(cut.span.start),
        Outcome::Refused { .. } => None,
    };
    assert_eq!(start, document.rfind("Item 1. Business"));
    Ok(())
}

#[test]
fn a_section_with_no_item_after_it_has_no_end() -> TestResult {
    let document = format!(
        "<html><body><p>Item 1. Business</p>{}</body></html>",
        prose("a", 300)
    );
    assert_eq!(
        refusal(&section(document.as_bytes(), "10-K", false, &rules()?)),
        Some((Refusal::EndNotFound, None))
    );
    Ok(())
}

#[test]
fn a_section_over_60_percent_of_the_document_is_an_overrun() -> TestResult {
    let document = format!(
        "<html><body><p>Item 1. Business</p>{}<p>Item 2. Properties</p>{}</body></html>",
        prose("a", 700),
        prose("b", 300)
    );
    assert_eq!(
        refusal(&section(document.as_bytes(), "10-K", false, &rules()?)),
        Some((Refusal::Overrun, Some(Method::Heading)))
    );
    Ok(())
}

/// The refusals before any method, in the table's order.
#[test]
fn a_form_with_no_rule_a_non_html_body_a_truncated_or_malformed_document_are_refused() -> TestResult
{
    let rules = rules()?;
    let document = ten_k(true, SECTION_WORDS);
    let malformed = format!("{document}<p");
    let refused = [
        refusal(&section(document.as_bytes(), "S-1", false, &rules)),
        refusal(&section(b"Item 1. Business", "10-K", false, &rules)),
        refusal(&section(document.as_bytes(), "10-K", true, &rules)),
        refusal(&section(malformed.as_bytes(), "10-K", false, &rules)),
    ];
    assert_eq!(
        refused.map(|found| found.map(|(refusal, _)| refusal)),
        [
            Some(Refusal::NoRuleForForm),
            Some(Refusal::NotHtml),
            Some(Refusal::DocumentTruncated),
            Some(Refusal::MalformedDocument)
        ]
    );
    Ok(())
}

/// A `10-K/A` and a `10-KT` read the `10-K` rule; a `20-F` its own item 4, ending at 4A.
#[test]
fn an_amendment_reads_its_familys_rule_and_a_20_f_cuts_item_4() -> TestResult {
    let rules = rules()?;
    let ten_k = ten_k(true, SECTION_WORDS);
    let twenty_f = format!(
        "<html><body><p>Item 4. Information on the Company</p>{}<p>Item 4A. Unresolved Staff Comments</p>{}</body></html>",
        prose("c", 400),
        prose("d", 400)
    );
    let method = |outcome: Outcome| match outcome {
        Outcome::Cut(cut) => Some((cut.span.method, cut.words)),
        Outcome::Refused { .. } => None,
    };
    assert_eq!(
        [
            method(section(ten_k.as_bytes(), "10-K/A", false, &rules)),
            method(section(ten_k.as_bytes(), "10-KT", false, &rules)),
            method(section(twenty_f.as_bytes(), "20-F", false, &rules)),
        ],
        [
            Some((Method::ContentsAnchor, SECTION_WORDS + 3)),
            Some((Method::ContentsAnchor, SECTION_WORDS + 3)),
            Some((Method::Heading, 400 + 6)),
        ]
    );
    Ok(())
}

/// Both methods are computed apart for check C5; the anchor's span starts at the block the
/// anchor precedes, so here both start at the heading.
#[test]
fn both_methods_place_a_span_on_a_linked_document() -> TestResult {
    let document = ten_k(true, SECTION_WORDS);
    let both = methods(document.as_bytes(), "10-K", &rules()?).map_err(|why| format!("{why:?}"))?;
    let starts = (
        both.contents_anchor.map(|span| span.start),
        both.heading.map(|span| span.start),
    );
    assert_eq!(
        starts,
        (
            at(&document, "Item&nbsp;1. Business"),
            at(&document, "Item&nbsp;1. Business")
        )
    );
    Ok(())
}

#[test]
fn the_committed_rules_read_and_a_rules_file_with_an_unknown_directive_is_refused() -> TestResult {
    let committed = rules()?;
    let refused = Rules::parse("form 10-K\nitem 1\nheading item 1 business\nnext 1a\nwhere x\n");
    let ten_k = committed.rule_for("10-K").map(|rule| rule.next.clone());
    let forty_f = committed
        .rule_for("40-F")
        .map(|rule| (rule.is_numbered(), rule.exhibits.clone()));
    assert_eq!(
        (ten_k, refused.map_err(|why| why.line), forty_f),
        (
            Some(["1a", "1b", "1c", "2"].map(str::to_owned).to_vec()),
            Err(5),
            Some((false, vec!["EX-99".to_owned()]))
        )
    );
    Ok(())
}

#[test]
fn normalized_words_drop_punctuation_and_case() {
    assert_eq!(
        normalized("ITEM 1. \u{2014} Business"),
        ["item", "1", "business"].map(str::to_owned).to_vec()
    );
}

/// The section of exactly 150 words is cut; one word fewer is `too_short` (section 12.4).
#[test]
fn a_section_of_150_words_is_cut_and_of_149_is_too_short() -> TestResult {
    let rules = rules()?;
    let words = |document: &str| match section(document.as_bytes(), "10-K", false, &rules) {
        Outcome::Cut(cut) => Some(cut.words),
        Outcome::Refused { .. } => None,
    };
    let heading_words = 3;
    assert_eq!(
        (
            words(&ten_k(true, MIN_WORDS - heading_words)),
            words(&ten_k(true, MIN_WORDS - heading_words - 1)),
        ),
        (Some(MIN_WORDS), None)
    );
    Ok(())
}

/// `start` lines, 300 words, `end` lines, 400 words, then Item 2 and 300 words.
fn between(start: &str, end: &str) -> String {
    format!(
        "<html><body><p>PART I</p>{start}{}{end}{}<p>Item 2. Properties</p>{}</body></html>",
        prose("a", SECTION_WORDS),
        prose("b", 400),
        prose("c", 300)
    )
}

fn span(document: &str, form: &str) -> Result<Option<(Method, usize, usize)>, Refusal> {
    let rules = Rules::committed().map_err(|_| Refusal::NoRuleForForm)?;
    match section(document.as_bytes(), form, false, &rules) {
        Outcome::Cut(cut) => Ok(Some((cut.span.method, cut.span.start, cut.span.end))),
        Outcome::Refused { refusal, .. } => Err(refusal),
    }
}

const SPLIT_START: &str = "<p>Item 1.</p><p>Business</p>";
const RISK: &str = "<p>Item 1A. Risk Factors</p>";

/// Step 3a. Measured 2026-12-05 over 5,396 stored documents: 128 `heading_not_found` are cut
/// this way (section 12.4).
#[test]
fn a_heading_split_over_two_blocks_is_cut_by_the_second_pass() {
    let ten_k = between(SPLIT_START, "<p>Item 1A.</p><p>Risk Factors</p>");
    let twenty_f = format!(
        "<html><body><p>ITEM 4.</p><p>INFORMATION ON THE COMPANY</p>{}<p>ITEM 4A.</p><p>UNRESOLVED STAFF COMMENTS</p>{}</body></html>",
        prose("a", SECTION_WORDS),
        prose("b", 400)
    );
    let heading = |document: &str, start: &str, end: &str| {
        Ok(at(document, start)
            .zip(at(document, end))
            .map(|(start, end)| (Method::Heading, start, end)))
    };
    assert_eq!(
        [span(&ten_k, "10-K"), span(&twenty_f, "20-F")],
        [
            heading(&ten_k, "Item 1.<", "Item 1A.<"),
            heading(&twenty_f, "ITEM 4.<", "ITEM 4A.<")
        ]
    );
}

/// The second pass reads only a document the first refused as `heading_not_found`: here its
/// joined blocks would hold a second candidate and refuse the cut as `ambiguous_start`.
#[test]
fn a_document_the_first_pass_cuts_has_the_same_span_with_a_split_heading_beside_it() {
    let real = format!("<p>Item 1. Business</p>{}", prose("x", 10));
    let alone = between(&real, RISK);
    let beside = between(&format!("{SPLIT_START}<p>See below.</p>{real}"), RISK);
    let moved = beside.len() - alone.len();
    let shifted = span(&alone, "10-K")
        .map(|placed| placed.map(|(method, start, end)| (method, start + moved, end + moved)));
    assert_eq!(
        (span(&beside, "10-K"), at(&beside, "Item 1. Business")),
        (shifted, shifted.ok().flatten().map(|placed| placed.1))
    );
}

/// Each spelling of the 10-K's next label is item 1A and ends item 1. Measured 2026-12-05:
/// 8 stored 10-K cuts ran through Risk Factors to a later item, and 7 were `overrun`.
#[test]
fn item_1_dot_a_however_it_is_spelled_ends_item_1() {
    let spellings = [
        "Item 1.A. Risk Factors",
        "Item 1 A. Risk Factors",
        "Item1A. Risk Factors",
        "ITEM 1.A",
        "Item 1-A Risk Factors",
        "Item 1A. A Summary of Our Risks",
    ];
    let ends: Vec<bool> = spellings
        .iter()
        .map(|spelling| {
            let document = between("<p>Item 1. Business</p>", &format!("<p>{spelling}</p>"));
            let end = span(&document, "10-K")
                .ok()
                .flatten()
                .map(|placed| placed.2);
            end.is_some() && end == at(&document, spelling)
        })
        .collect();
    assert_eq!(ends, [true; 6]);
}

/// A letter in parentheses is a paragraph of the item, not the next item. Measured 2026-12-05
/// (section 12.4): 32 of the 34 such labels in the stored 10-K documents are paragraphs.
#[test]
fn a_letter_in_parentheses_is_a_paragraph_of_item_1_and_ends_nothing() {
    let ends: Vec<bool> = ["Item 1(a). General Development of Business", "ITEM 1 (b)"]
        .iter()
        .map(|part| {
            let document = between(&format!("<p>Item 1. Business</p><p>{part}</p>"), RISK);
            let end = span(&document, "10-K")
                .ok()
                .flatten()
                .map(|placed| placed.2);
            end.is_some() && end == at(&document, "Item 1A.")
        })
        .collect();
    assert_eq!(ends, [true; 2]);
}

/// The contents method reads its entries the same way: the entry `Item 1.A.` is the next one.
#[test]
fn a_contents_entry_spelled_item_1_dot_a_is_the_next_entry() {
    let entries = [
        ("i1", "Item 1. Business"),
        ("i1a", "Item 1.A. Risk Factors"),
        ("i2", "Item 2. Properties"),
    ];
    let rows: String = entries
        .iter()
        .map(|(id, text)| format!("<tr><td><a href=\"#{id}\">{text}</a></td></tr>"))
        .collect();
    let body: String = entries
        .iter()
        .map(|(id, text)| format!("<div id=\"{id}\"><p>{text}</p></div>{}", prose(id, 300)))
        .collect();
    let document = format!("<html><body><table>{rows}</table>{body}</body></html>");
    assert_eq!(
        span(&document, "10-K"),
        Ok(document
            .rfind("Item 1. Business")
            .zip(document.rfind("Item 1.A."))
            .map(|(start, end)| (Method::ContentsAnchor, start, end)))
    );
}

/// The 20-F's item 4 has lettered parts, so `Item 4.A.` is a part of it and only the joined
/// `Item 4A` or `ITEM4A` the next item (`parts lettered` in the rules file).
#[test]
fn in_a_20_f_item_4_dot_a_is_a_part_of_item_4_and_item_4a_ends_it() {
    let ends: Vec<bool> = ["Item 4A. Unresolved Staff Comments", "ITEM4A UNRESOLVED STAFF COMMENTS"]
        .iter()
        .map(|next| {
            let document = format!(
                "<html><body><p>Item 4. Information on the Company</p><p>Item 4.A. History and Development of the Company</p>{}<p>Item 4 B. Business Overview</p>{}<p>{next}</p>{}<p>Item 5. Operating and Financial Review and Prospects</p>{}</body></html>",
                prose("a", 200),
                prose("b", 200),
                prose("c", 50),
                prose("d", 600)
            );
            let end = span(&document, "20-F").ok().flatten().map(|placed| placed.2);
            end.is_some() && end == at(&document, next)
        })
        .collect();
    assert_eq!(ends, [true; 2]);
}

/// A label of the section's own item with another title after it names nothing.
#[test]
fn a_lone_item_1_label_followed_by_an_unrelated_block_is_not_joined() {
    let document = between("<p>Item 1.</p><p>Financial Statements</p>", RISK);
    assert_eq!(span(&document, "10-K"), Err(Refusal::HeadingNotFound));
}

/// The first block must be a whole label: a title broken after its first words is not joined.
#[test]
fn a_block_holding_more_than_the_label_takes_no_title() {
    let document = between("<p>Items 1 and 2. Business and</p><p>Properties</p>", RISK);
    assert_eq!(span(&document, "10-K"), Err(Refusal::HeadingNotFound));
}

/// Only the section's own label takes a title: the next item's label stays a block of its own
/// and ends the section, whatever follows it. Joined to the sentence it would head no item.
#[test]
fn a_lone_label_before_a_sentence_still_ends_the_section() {
    let sentence =
        "The risks below are not the only ones we face and each of them could harm our results";
    let document = between(SPLIT_START, &format!("<p>Item 1A.</p><p>{sentence}</p>"));
    assert_eq!(
        span(&document, "10-K").map(|placed| placed.map(|placed| placed.2)),
        Ok(at(&document, "Item 1A.<"))
    );
}

/// The join takes the label and the one block after it. Measured 2026-12-05 (section 12.4): a
/// join over an empty block between them cuts no stored document more and refuses one cut.
#[test]
fn a_label_and_a_title_with_a_block_between_them_are_not_joined() {
    let document = between("<p>Item 1.</p><p>*</p><p>Business</p>", RISK);
    assert_eq!(span(&document, "10-K"), Err(Refusal::HeadingNotFound));
}

/// Step 3a is the heading rule alone: a contents list split the same way links `Item 1.` and
/// `Item 2.` and not Item 1A, so the contents method over the joined blocks would end at Item 2.
#[test]
fn the_second_pass_does_not_read_a_split_contents_list() {
    let document = format!(
        "<html><body><p><a href=\"#i1\">Item 1.</a></p><p>Business</p><p>3</p><p><a href=\"#i2\">Item 2. Properties</a></p><p>9</p><div id=\"i1\">{SPLIT_START}</div>{}{RISK}{}<div id=\"i2\"><p>Item 2. Properties</p></div>{}</body></html>",
        prose("a", SECTION_WORDS),
        prose("b", 400),
        prose("c", 300)
    );
    assert_eq!(
        span(&document, "10-K"),
        Ok(document
            .rfind("Item 1.<")
            .zip(at(&document, "Item 1A."))
            .map(|(start, end)| (Method::Heading, start, end)))
    );
}

/// `methods` gives structural check C5 the second pass's heading span, the span the cut has.
#[test]
fn the_heading_method_reports_the_second_passs_span() -> TestResult {
    let document = between(SPLIT_START, RISK);
    let rules = Rules::committed().map_err(|why| why.to_string())?;
    let heading = methods(document.as_bytes(), "10-K", &rules)
        .map_err(|why| format!("{why:?}"))?
        .heading
        .map(|span| (span.method, span.start, span.end));
    assert_eq!(
        (heading.is_some(), Ok(heading)),
        (true, span(&document, "10-K"))
    );
    Ok(())
}

/// `parts` takes `lettered` once and nothing else.
#[test]
fn a_parts_directive_reads_lettered_once_and_nothing_else() {
    let read = |last: &str| {
        Rules::parse(&format!(
            "form 20-F\nitem 4\nheading item 4 information on the company\nnext 4a 5\n{last}"
        ))
        .map(|rules| {
            rules
                .rules
                .iter()
                .map(|rule| rule.lettered_parts)
                .collect::<Vec<bool>>()
        })
        .map_err(|why| why.line)
    };
    assert_eq!(
        [
            read(""),
            read("parts lettered\n"),
            read("parts numbered\n"),
            read("parts lettered\nparts lettered\n"),
        ],
        [Ok(vec![false]), Ok(vec![true]), Err(5), Err(6)]
    );
}

/// A linked document whose contents list has no usable Item 1A entry: its next entry is
/// `next_entry`, and the body holds `inside` after the section's prose, then Item 1A and Item 2.
fn linked_without_1a(inside: &str) -> String {
    let rows = "<tr><td><a href=\"#i1\">Item 1. Business</a></td></tr><tr><td>Item 1A. Risk Factors</td></tr><tr><td><a href=\"#i2\">Item 2. Properties</a></td></tr>";
    format!(
        "<html><body><table>{rows}</table><div id=\"i1\"><p>Item 1. Business</p></div>{}{inside}{}<p>Item 1A. Risk Factors</p>{}<div id=\"i2\"><p>Item 2. Properties</p></div>{}</body></html>",
        prose("a", SECTION_WORDS),
        prose("b", 100),
        prose("c", 400),
        prose("d", 300)
    )
}

/// Version 3: a contents cut ends at the first heading of a `next` item after its start when that
/// comes before the next entry's target. Measured 2026-12-12 over 9,075 stored primaries: 21 10-K
/// contents cuts ran through Risk Factors to the next linked entry.
#[test]
fn a_contents_cut_ends_at_the_bodys_item_1a_heading_before_the_next_entry() {
    let document = linked_without_1a("");
    assert_eq!(
        span(&document, "10-K"),
        Ok(document
            .rfind("Item 1. Business")
            .zip(document.rfind("Item 1A. Risk Factors"))
            .map(|(start, end)| (Method::ContentsAnchor, start, end)))
    );
}

/// Only an item of the rule's `next` list ends a contents cut early. Symptom of the unrestricted
/// read, 2026-12-12: an `Item 7.` cross-reference line cut a 10-K from 8,248 words to 740.
#[test]
fn a_cross_reference_to_another_item_does_not_end_a_contents_cut() {
    let document = linked_without_1a("<p>Item 7. Management's Discussion and Analysis</p>");
    assert_eq!(
        span(&document, "10-K").map(|placed| placed.map(|placed| placed.2)),
        Ok(document.rfind("Item 1A. Risk Factors"))
    );
}

/// `ltem 1A.`, `Item lA.` and `ITEM IA.` read item 1A. Measured 2026-12-12: 7 stored 10-K cuts
/// ran through Risk Factors from such a heading. `1tem` has no stored case: dropping it changed 0
/// of the 9,075 outcomes (2026-12-12), so this test is its only producer.
#[test]
fn item_1a_typed_with_a_letter_for_a_digit_ends_item_1() {
    let ends: Vec<bool> = [
        "ltem 1A. Risk Factors",
        "1tem 1A. Risk Factors",
        "Item lA. Risk Factors",
        "ITEM IA. RISK FACTORS",
    ]
    .iter()
    .map(|spelling| {
        let document = between("<p>Item 1. Business</p>", &format!("<p>{spelling}</p>"));
        let end = span(&document, "10-K")
            .ok()
            .flatten()
            .map(|placed| placed.2);
        end.is_some() && end == at(&document, spelling)
    })
    .collect();
    assert_eq!(ends, [true; 4]);
}

/// A `title` of the rules file heads its item with no `Item` before it; any other block starting
/// with a lettered number does not. Symptom of reading every lettered `next` number, 2026-12-12:
/// `$1B - $2B`, `1B/2` (a trial phase) and two wrapped cross-references ended 5 stored cuts early.
/// A trailing page number is dropped before the match; dropping it changed 0 of the 9,075 stored
/// outcomes (2026-12-12), so `1A. Risk Factors 12` here is its only producer.
#[test]
fn only_a_title_of_the_rules_heads_an_item_with_no_item_word() {
    let ends_at = |block: &str, heading: &str| {
        let document = between(
            "<p>Item 1. Business</p>",
            &format!("<p>{block}</p>{}{RISK}", prose("e", 50)),
        );
        let end = span(&document, "10-K")
            .ok()
            .flatten()
            .map(|placed| placed.2);
        end.is_some() && end == at(&document, heading)
    };
    assert_eq!(
        [
            ends_at("1A. Risk Factors", "1A. Risk Factors"),
            ends_at("1A. Risk Factors 12", "1A. Risk Factors 12"),
            ends_at("1B/2", "Item 1A."),
            ends_at("$1B - $2B", "Item 1A."),
            ends_at("1C. Cybersecurity to", "Item 1A."),
            ends_at("1A. Risk Factors of", "Item 1A."),
        ],
        [true; 6]
    );
}

/// A linked document: one contents row per `(anchor, entry)`, then `body`.
fn linked(rows: &[(&str, &str)], body: &str) -> String {
    let rows: String = rows
        .iter()
        .map(|(id, entry)| format!("<tr><td><a href=\"#{id}\">{entry}</a></td></tr>"))
        .collect();
    format!("<html><body><table>{rows}</table>{body}</body></html>")
}

/// The contents cut's end, or `None` when it is refused or placed by another method.
fn contents_end(document: &str, form: &str) -> Option<usize> {
    span(document, form)
        .ok()
        .flatten()
        .filter(|placed| placed.0 == Method::ContentsAnchor)
        .map(|placed| placed.2)
}

/// The early end holds for a 20-F too: its item 4 ends at the body's `Item 4A` heading before the
/// next entry, Item 5. Measured 2026-12-12 over 9,075 stored primaries: 27 20-F cuts.
#[test]
fn a_20_f_contents_cut_ends_at_the_bodys_item_4a_heading_before_the_next_entry() {
    let document = linked(
        &[
            ("i4", "Item 4. Information on the Company"),
            ("i5", "Item 5. Operating and Financial Review and Prospects"),
        ],
        &format!(
            "<div id=\"i4\"><p>Item 4. Information on the Company</p></div>{}<p>Item 4A. Unresolved Staff Comments</p>{}<div id=\"i5\"><p>Item 5. Operating and Financial Review and Prospects</p></div>{}",
            prose("a", SECTION_WORDS),
            prose("b", 100),
            prose("c", 400)
        ),
    );
    assert_eq!(
        contents_end(&document, "20-F"),
        document.rfind("Item 4A. Unresolved Staff Comments")
    );
}

/// The early end is whichever comes first: a next entry's anchor before the body's `Item 1A`
/// heading still ends the cut. Measured 2026-12-12: reading the heading alone changed 154 of the
/// 9,075 stored cuts.
#[test]
fn a_next_entrys_anchor_before_the_item_1a_heading_ends_a_contents_cut() {
    let document = linked(
        &[
            ("i1", "Item 1. Business"),
            ("i1a", "Item 1A. Risk Factors"),
            ("i2", "Item 2. Properties"),
        ],
        &format!(
            "<div id=\"i1\"><p>Item 1. Business</p></div>{}<div id=\"i1a\"><p>Back to Contents</p></div><p>Item 1A. Risk Factors</p>{}<div id=\"i2\"><p>Item 2. Properties</p></div>{}",
            prose("a", SECTION_WORDS),
            prose("b", 400),
            prose("c", 300)
        ),
    );
    assert_eq!(
        contents_end(&document, "10-K"),
        document.rfind("Back to Contents")
    );
}

/// Any item of the `next` list ends a contents cut early, not only its first. Measured 2026-12-12:
/// 1 stored cut (`53148f789268`) ends at Item 1B this way.
#[test]
fn a_body_heading_of_a_later_next_item_ends_a_contents_cut() {
    let document = linked(
        &[("i1", "Item 1. Business"), ("i2", "Item 2. Properties")],
        &format!(
            "<div id=\"i1\"><p>Item 1. Business</p></div>{}<p>Item 1B. Unresolved Staff Comments</p>{}<div id=\"i2\"><p>Item 2. Properties</p></div>{}",
            prose("a", SECTION_WORDS),
            prose("b", 100),
            prose("c", 300)
        ),
    );
    assert_eq!(
        contents_end(&document, "10-K"),
        document.rfind("Item 1B. Unresolved Staff Comments")
    );
}

/// `title` takes an item number and at least one word of its title.
#[test]
fn a_title_directive_needs_a_number_and_a_title() {
    let read = |last: &str| {
        Rules::parse(&format!(
            "form 10-K\nitem 1\nheading item 1 business\nnext 1a\n{last}"
        ))
        .map(|rules| {
            rules
                .rules
                .iter()
                .map(|rule| rule.titles.clone())
                .collect::<Vec<_>>()
        })
        .map_err(|why| why.line)
    };
    assert_eq!(
        [read("title 1A. Risk Factors\n"), read("title 1a\n")],
        [Ok(vec![vec!["1a risk factors".to_owned()]]), Err(5)]
    );
}

const DESCRIPTION: &str = "<p>DESCRIPTION OF THE BUSINESS</p>";
const AIF_RISK: &str = "<p>RISK FACTORS</p>";

/// An Annual Information Form as a 40-F's EX-99 carries it: a contents list of headings with no
/// page numbers, then each section's heading and prose. `description` is the business heading's
/// block, or empty; `end` the block that follows the business section.
fn aif(description: &str, end: &str) -> String {
    format!(
        "<html><body><p>ANNUAL INFORMATION FORM</p><p>TABLE OF CONTENTS</p><p>CORPORATE STRUCTURE</p><p>GENERAL DEVELOPMENT OF THE BUSINESS</p>{description}{AIF_RISK}<p>DIVIDENDS</p>\
         <p>CORPORATE STRUCTURE</p>{}<p>GENERAL DEVELOPMENT OF THE BUSINESS</p>{}{description}{}{end}{}<p>DIVIDENDS</p>{}</body></html>",
        prose("a", 200),
        prose("g", 200),
        if description.is_empty() { String::new() } else { prose("d", SECTION_WORDS) },
        prose("r", 200),
        prose("v", 100)
    )
}

fn cut_of(document: &str, form: &str) -> Option<(Method, usize, usize, usize)> {
    let rules = Rules::committed().ok()?;
    match section(document.as_bytes(), form, false, &rules) {
        Outcome::Cut(cut) => Some((cut.span.method, cut.span.start, cut.span.end, cut.words)),
        Outcome::Refused { .. } => None,
    }
}

/// The 40-F's description is in its Annual Information Form (section 12.4, version 4): from the
/// body's business heading to the next `end` heading; the contents list's lines are skipped, and
/// the general development heading is no second candidate.
#[test]
fn an_annual_information_form_is_cut_from_its_business_heading_to_the_next_end_heading() {
    let document = aif(DESCRIPTION, AIF_RISK);
    assert_eq!(
        cut_of(&document, "40-F"),
        document
            .rfind("DESCRIPTION OF THE BUSINESS")
            .zip(document.rfind("RISK FACTORS"))
            .map(|(start, end)| (Method::Heading, start, end, SECTION_WORDS + 4))
    );
}

/// Headings are read in the rules file's order: with no description heading, the general
/// development heading starts the section.
#[test]
fn with_no_description_heading_the_general_development_heading_starts_the_section() {
    let document = aif("", AIF_RISK);
    assert_eq!(
        cut_of(&document, "40-F"),
        document
            .rfind("GENERAL DEVELOPMENT OF THE BUSINESS")
            .zip(document.rfind("RISK FACTORS"))
            .map(|(start, end)| (Method::Heading, start, end, 200 + 5))
    );
}

/// Each `end` ends the section, the first one after the heading; a leading label (`Item 4:`,
/// `Item IV.`, `4.`) is dropped from a heading and an end before they are compared.
#[test]
fn a_labelled_heading_and_any_labelled_end_delimit_the_section() {
    let labelled = |heading: &str, end: &str| {
        let document = format!(
            "<html><body><p>{heading}</p>{}<p>{end}</p>{}</body></html>",
            prose("d", SECTION_WORDS),
            prose("e", SECTION_WORDS)
        );
        let words = SECTION_WORDS + heading.split_whitespace().count();
        cut_of(&document, "40-F")
            == document
                .find(heading)
                .zip(document.find(end))
                .map(|(start, stop)| (Method::Heading, start, stop, words))
    };
    assert_eq!(
        [
            labelled("ITEM 4: DESCRIPTION OF THE BUSINESS", "ITEM 5: DIVIDENDS"),
            labelled(
                "Item IV. Description of the Business",
                "Item V. Risk Factors"
            ),
            labelled(
                "3. Description of Our Business",
                "4. Description of Capital Structure"
            ),
            labelled(
                "Item 5 Narrative Description of the Business",
                "Market for Securities"
            ),
            labelled("Description of Business", "Dividend Policy"),
            labelled("Development of the Business", "Dividends and Distributions"),
        ],
        [true; 6]
    );
}

/// An item heading ends nothing in a rule with no item numbers; with no `end` after the heading
/// the section has no end.
#[test]
fn an_item_heading_does_not_end_an_annual_information_forms_section() {
    let document = format!(
        "<html><body>{DESCRIPTION}{}<p>Item 5. Market for Equity</p>{}</body></html>",
        prose("d", SECTION_WORDS),
        prose("e", 100)
    );
    assert_eq!(span(&document, "40-F"), Err(Refusal::EndNotFound));
}

/// A heading with another heading or an `end` of the rule fewer than 150 words after it is a
/// contents line. At 150 words it is the section.
#[test]
fn a_heading_149_words_before_an_end_is_a_contents_line_and_150_words_is_the_section() {
    let only = |words: usize| {
        let document = format!(
            "<html><body>{DESCRIPTION}<p>{}</p>{AIF_RISK}{}</body></html>",
            (0..words)
                .map(|at| format!("d{at}"))
                .collect::<Vec<_>>()
                .join(" "),
            prose("r", 200)
        );
        span(&document, "40-F").map(|placed| placed.map(|(method, ..)| method))
    };
    assert_eq!(
        [only(MIN_WORDS - 1), only(MIN_WORDS)],
        [Err(Refusal::HeadingNotFound), Ok(Some(Method::Heading))]
    );
}

/// The contents method is not read in a rule with no item numbers: a link to an anchor placed
/// before the heading moves no start, and `methods` reports no contents span.
#[test]
fn a_linked_contents_list_is_not_read_in_a_rule_with_no_item_numbers() -> TestResult {
    let document = format!(
        "<html><body><p><a href=\"#d\">DESCRIPTION OF THE BUSINESS</a></p><p><a href=\"#r\">RISK FACTORS</a></p>\
         <div id=\"d\"><p>Photo caption</p></div>{DESCRIPTION}{}<div id=\"r\"></div>{AIF_RISK}{}</body></html>",
        prose("d", SECTION_WORDS),
        prose("r", 200)
    );
    let both = methods(document.as_bytes(), "40-F", &rules()?).map_err(|why| format!("{why:?}"))?;
    assert_eq!(
        (
            span(&document, "40-F")
                .ok()
                .flatten()
                .map(|(method, start, _)| (method, start)),
            both.contents_anchor,
        ),
        (
            document
                .rfind("DESCRIPTION OF THE BUSINESS")
                .map(|start| (Method::Heading, start)),
            None
        )
    );
    Ok(())
}

/// A rule reads its form's primary document, typed exactly as the form, and each listed exhibit
/// type and `<type>.<suffix>`, ignoring case; the 10-K rule lists none.
#[test]
fn a_rule_reads_its_primary_document_and_its_listed_exhibit_types() -> TestResult {
    let rules = rules()?;
    let reads = |form: &str, kind: &str| {
        rules
            .rule_for(form)
            .is_some_and(|rule| rule.reads(form, kind))
    };
    assert_eq!(
        [
            reads("40-F", "40-F"),
            reads("40-F/A", "40-F/A"),
            reads("40-F", "EX-99"),
            reads("40-F", "EX-99.1"),
            reads("40-F", "ex-99.12"),
            reads("40-F", "EX-99.B3(A)"),
            reads("40-F", "40-f"),
            reads("40-F", "EX-991"),
            reads("40-F", "EX-99."),
            reads("40-F", "EX-97"),
            reads("10-K", "EX-21.1"),
        ],
        [true, true, true, true, true, true, false, false, false, false, false]
    );
    Ok(())
}

/// A rule holds an item and a next list, or ends alone; `exhibit` takes one type, once; an `end`
/// of no word is refused, since it would end the section at every block of punctuation alone.
#[test]
fn a_rule_mixing_an_item_with_ends_or_repeating_an_exhibit_is_refused() {
    let read = |text: &str| Rules::parse(text).map(|_| ()).map_err(|why| why.line);
    assert_eq!(
        [
            read("form 40-F\nheading description of business\nend risk factors\nexhibit EX-99\n"),
            read("form 40-F\nitem 4\nheading description of business\nnext 5\nend risk factors\n"),
            read("form 40-F\nheading description of business\n"),
            read("form 40-F\nheading description of business\nend dividends\nparts lettered\n"),
            read("form 40-F\nheading description of business\nend dividends\nexhibit EX-99\nexhibit EX-99\n"),
            read("form 40-F\nheading description of business\nend dividends\nexhibit EX-99 EX-13\n"),
            read("form 40-F\nheading description of business\nend dividends\nend --\n"),
        ],
        [Ok(()), Err(0), Err(0), Err(0), Err(5), Err(4), Err(4)]
    );
}

/// `Item 1. Description of Business` is a 10-K heading (version 4). Measured 2026-12-19: 75 of
/// the 131 roster 10-K refused `heading_not_found` under version 3 hold it (section 12.4).
#[test]
fn item_1_description_of_business_heads_a_10_k_section() {
    let document = between("<p>Item 1. Description of Business</p>", RISK);
    assert_eq!(
        span(&document, "10-K"),
        Ok(document
            .find("Item 1. Description")
            .zip(document.find("Item 1A."))
            .map(|(start, end)| (Method::Heading, start, end)))
    );
}

/// Another heading of the rule after a line makes it a contents line too, though no `end` comes
/// within 150 words: the contents list here names no end.
#[test]
fn a_heading_followed_by_another_heading_of_the_rule_is_a_contents_line() {
    let document = format!(
        "<html><body>{DESCRIPTION}<p>GENERAL DEVELOPMENT OF THE BUSINESS</p>{}{DESCRIPTION}{}{AIF_RISK}{}</body></html>",
        prose("i", 200),
        prose("d", SECTION_WORDS),
        prose("r", 300)
    );
    assert_eq!(
        span(&document, "40-F").map(|placed| placed.map(|(_, start, _)| start)),
        Ok(document.rfind("DESCRIPTION OF THE BUSINESS"))
    );
}
