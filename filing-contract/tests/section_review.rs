//! Review s15-rev-1: one killing test per surviving mutation of the cut (section 12.4).

use filing_contract::section::{section, Method, Outcome, Refusal, Rules};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn prose(prefix: &str, count: usize) -> String {
    let words: Vec<String> = (0..count).map(|at| format!("{prefix}{at}")).collect();
    words
        .chunks(50)
        .map(|chunk| format!("<p>{}</p>\n", chunk.join(" ")))
        .collect()
}

fn rules() -> Result<Rules, Box<dyn std::error::Error>> {
    Ok(Rules::committed().map_err(|why| why.to_string())?)
}

type Placed = Result<(Method, usize, usize, usize), (Refusal, Option<Method>)>;

fn cut(document: &str, form: &str) -> Result<Placed, Box<dyn std::error::Error>> {
    Ok(match section(document.as_bytes(), form, false, &rules()?) {
        Outcome::Cut(cut) => Ok((cut.span.method, cut.span.start, cut.span.end, cut.words)),
        Outcome::Refused { refusal, method } => Err((refusal, method)),
    })
}

fn refusal_of(document: &str) -> Result<Option<Refusal>, Box<dyn std::error::Error>> {
    Ok(cut(document, "10-K")?.err().map(|(refusal, _)| refusal))
}

fn start_of(document: &str) -> Result<Option<usize>, Box<dyn std::error::Error>> {
    Ok(cut(document, "10-K")?.ok().map(|(_, start, _, _)| start))
}

fn end_of(document: &str) -> Result<Option<usize>, Box<dyn std::error::Error>> {
    Ok(cut(document, "10-K")?.ok().map(|(_, _, end, _)| end))
}

const TAIL: &str = "<p>Item 1A. Risk Factors</p>";

/// A document: `lines` before PART I, then the real heading, 300 words, Item 1A and 400 words.
fn after(lines: &str) -> String {
    format!(
        "<html><body>{lines}<p>PART I</p><p>Item 1. Business</p>{}{TAIL}{}</body></html>",
        prose("a", 300),
        prose("b", 400)
    )
}

fn real_start(document: &str) -> Option<usize> {
    document.rfind("Item 1. Business")
}

// kills html-case
#[test]
fn an_uppercase_html_tag_is_html() -> TestResult {
    let document = after("")
        .replace("<html>", "<HTML>")
        .replace("</html>", "</HTML>");
    assert_eq!(start_of(&document)?, real_start(&document));
    Ok(())
}

// kills incorporated-reference-only
#[test]
fn a_short_section_incorporated_herein_is_incorporated_by_reference() -> TestResult {
    let document = format!(
        "<html><body><p>Item 1. Business</p><p>The information is incorporated herein from the proxy.</p>{TAIL}{}</body></html>",
        prose("b", 400)
    );
    assert_eq!(
        refusal_of(&document)?,
        Some(Refusal::IncorporatedByReference)
    );
    Ok(())
}

// kills min-words-149: the literal 150 of section 12.4, not the constant
#[test]
fn a_section_of_149_words_is_too_short() -> TestResult {
    let document = format!(
        "<html><body><p>Item 1. Business</p>{}{TAIL}{}</body></html>",
        prose("a", 146),
        prose("b", 400)
    );
    assert_eq!(refusal_of(&document)?, Some(Refusal::TooShort));
    Ok(())
}

/// Section `section` words (heading included) in a document of 1,000 words.
fn of_thousand(section: usize) -> String {
    format!(
        "<html><body><p>Item 1. Business</p>{}<p>Item 2. Properties</p>{}</body></html>",
        prose("a", section - 3),
        prose("b", 1000 - section - 3)
    )
}

// kills overrun-ge, overrun-61, overrun-59: the literal 60% of section 12.4
#[test]
fn a_section_of_exactly_60_percent_is_cut_and_one_word_more_is_an_overrun() -> TestResult {
    assert_eq!(
        (
            refusal_of(&of_thousand(600))?,
            refusal_of(&of_thousand(601))?
        ),
        (None, Some(Refusal::Overrun))
    );
    Ok(())
}

/// A linked contents list naming only the business section.
fn only_business_linked(anchor_at_end: bool) -> String {
    let anchor = "<a name=\"i1\"></a>";
    let (early, late) = if anchor_at_end {
        ("", anchor)
    } else {
        (anchor, "")
    };
    format!(
        "<html><body><table><tr><td><a href=\"#i1\">Item 1. Business</a></td><td>3</td></tr></table><p>PART I</p>{early}<p>Item 1. Business</p>{}{TAIL}{}<p>Item 2. Properties</p>{}{late}</body></html>",
        prose("a", 300),
        prose("b", 400),
        prose("c", 400)
    )
}

// kills contents-end-fallback-off and tok-name-anchor-off
#[test]
fn a_contents_link_with_no_next_entry_ends_at_the_following_item_heading() -> TestResult {
    let document = only_business_linked(false);
    assert_eq!(
        cut(&document, "10-K")?
            .ok()
            .map(|(method, start, end, _)| (method, start, end)),
        Some((
            Method::ContentsAnchor,
            document.find("<a name").unwrap_or_default(),
            document.find(TAIL).unwrap_or_default() + "<p>".len()
        ))
    );
    Ok(())
}

// kills contents-refusal-falls-to-heading: a contents span with no end is a refusal, not a
// second try by heading
#[test]
fn a_contents_anchor_after_every_item_heading_is_end_not_found() -> TestResult {
    assert_eq!(
        refusal_of(&only_business_linked(true))?,
        Some(Refusal::EndNotFound)
    );
    Ok(())
}

// kills page-after-filter-off: two contents lines, each followed by its page, under the run of 5
#[test]
fn a_short_contents_list_with_pages_after_each_line_is_skipped() -> TestResult {
    let document = after("<p>Item 1. Business</p><p>3</p><p>Item 2. Properties</p><p>9</p>");
    assert_eq!(start_of(&document)?, real_start(&document));
    Ok(())
}

fn lines(items: &[&str]) -> String {
    items.iter().map(|line| format!("<p>{line}</p>")).collect()
}

const FIVE: [&str; 5] = [
    "Item 1. Business",
    "Item 1A. Risk Factors",
    "Item 1B. Unresolved Staff Comments",
    "Item 2. Properties",
    "Item 3. Legal Proceedings",
];

// kills contents-run-off, contents-run-le, contents-run-9, contents-run-3, run-backward-only
#[test]
fn five_item_lines_with_no_pages_are_contents_and_four_are_not() -> TestResult {
    let five = after(&lines(&FIVE));
    let four = after(&lines(&FIVE[..4]));
    assert_eq!(
        (start_of(&five)?, refusal_of(&four)?),
        (real_start(&five), Some(Refusal::AmbiguousStart))
    );
    Ok(())
}

// kills run-pages-break: the business line has no page, the lines after it do
#[test]
fn page_lines_between_later_contents_lines_do_not_end_the_run() -> TestResult {
    let document = after(&lines(&[
        "Item 1. Business",
        "Item 1A. Risk Factors",
        "9",
        "Item 1B. Unresolved Staff Comments",
        "12",
        "Item 2. Properties",
        "14",
        "Item 3. Legal Proceedings",
        "15",
    ]));
    assert_eq!(start_of(&document)?, real_start(&document));
    Ok(())
}

// kills run-forward-only: a 20-F's item 4 sits in the middle of its contents list
#[test]
fn a_20_f_contents_line_in_the_middle_of_the_run_is_skipped() -> TestResult {
    let contents = lines(&[
        "Item 1. Identity of Directors",
        "Item 2. Offer Statistics",
        "Item 3. Key Information",
        "Item 4. Information on the Company",
        "Item 4A. Unresolved Staff Comments",
        "Item 5. Operating Review",
    ]);
    let document = format!(
        "<html><body>{contents}<p>PART I</p><p>Item 4. Information on the Company</p>{}<p>Item 4A. Unresolved Staff Comments</p>{}</body></html>",
        prose("a", 300),
        prose("b", 400)
    );
    assert_eq!(
        cut(&document, "20-F")?.ok().map(|(_, start, _, _)| start),
        document.rfind("Item 4. Information on the Company")
    );
    Ok(())
}

// kills names-prefix: a contents row with its page in the same block is not the heading
#[test]
fn a_contents_row_holding_its_page_is_no_candidate() -> TestResult {
    let document = after(
        "<table><tr><td>Item 1. Business</td><td>3</td></tr><tr><td>Item 2. Properties</td><td>9</td></tr></table>",
    );
    assert_eq!(start_of(&document)?, real_start(&document));
    Ok(())
}

// kills items-plural-off: `Items 3 and 4` ends a combined section
#[test]
fn a_plural_items_heading_ends_the_section() -> TestResult {
    let document = format!(
        "<html><body><p>Items 1 and 2. Business and Properties</p>{}<p>Items 3 and 4. Legal Proceedings and Mine Safety</p>{}<p>Item 5. Market</p>{}</body></html>",
        prose("a", 300),
        prose("b", 300),
        prose("c", 400)
    );
    assert_eq!(end_of(&document)?, document.find("Items 3 and 4"));
    Ok(())
}

// kills heading-words-unbounded: a long paragraph opening with an item number is prose
#[test]
fn a_paragraph_of_more_than_15_words_naming_an_item_does_not_end_the_section() -> TestResult {
    let document = format!(
        "<html><body><p>Item 1. Business</p>{}<p>Item 7 of this report describes our results of operations in more detail for each of the segments named above</p>{}{TAIL}{}</body></html>",
        prose("a", 200),
        prose("x", 100),
        prose("b", 600)
    );
    assert_eq!(end_of(&document)?, document.find(TAIL).map(|at| at + 3));
    Ok(())
}

// kills heading-words-lt: a heading of exactly 15 words ends the section
#[test]
fn a_heading_of_exactly_15_words_ends_the_section() -> TestResult {
    let heading =
        "Item 1A. Risk Factors Relating to Our Business Operations and the Markets We Serve Today";
    let document = format!(
        "<html><body><p>Item 1. Business</p>{}<p>{heading}</p>{}<p>Item 2. Properties</p>{}</body></html>",
        prose("a", 300),
        prose("b", 300),
        prose("c", 400)
    );
    assert_eq!(
        (heading.split_whitespace().count(), end_of(&document)?),
        (15, document.find(heading))
    );
    Ok(())
}

// kills item-number-3digits: `Item 101 of Regulation S-K` is no item heading
#[test]
fn a_short_line_naming_regulation_s_k_item_101_does_not_end_the_section() -> TestResult {
    let document = format!(
        "<html><body><p>Item 1. Business</p>{}<p>Item 101 of Regulation S-K</p>{}{TAIL}{}</body></html>",
        prose("a", 200),
        prose("x", 100),
        prose("b", 700)
    );
    assert_eq!(end_of(&document)?, document.find(TAIL).map(|at| at + 3));
    Ok(())
}

// kills item-number-2letters
#[test]
fn an_item_number_with_two_letters_does_not_end_the_section() -> TestResult {
    let document = format!(
        "<html><body><p>Item 1. Business</p>{}<p>Item 1AB</p>{}{TAIL}{}</body></html>",
        prose("a", 200),
        prose("x", 100),
        prose("b", 700)
    );
    assert_eq!(end_of(&document)?, document.find(TAIL).map(|at| at + 3));
    Ok(())
}

// kills following-any-item: a running header naming the section's own item does not end it
#[test]
fn a_continued_heading_of_the_same_item_does_not_end_the_section() -> TestResult {
    let document = format!(
        "<html><body><p>Item 1. Business</p>{}<p>Item 1. Business (continued)</p>{}{TAIL}{}</body></html>",
        prose("a", 200),
        prose("x", 100),
        prose("b", 700)
    );
    assert_eq!(end_of(&document)?, document.find(TAIL).map(|at| at + 3));
    Ok(())
}

/// A linked contents list of `rows` (target, text), then the body.
fn linked(rows: &[(&str, &str)], body: &str) -> String {
    let rows: String = rows
        .iter()
        .map(|(target, text)| format!("<p><a href=\"#{target}\">{text}</a></p>"))
        .collect();
    format!("<html><body>{rows}<p>PART I</p>{body}</body></html>")
}

fn anchored(id: &str, heading: &str, words: usize) -> String {
    format!(
        "<div id=\"{id}\"><p>{heading}</p></div>{}",
        prose(id, words)
    )
}

// kills without-page-len1: a two-word entry `Item 2` keeps its item number
#[test]
fn a_contents_entry_of_two_words_names_its_item() -> TestResult {
    let body = [
        anchored("i1", "Item 1. Business", 300),
        anchored("i1a", "Item 1A. Risk Factors", 200),
        anchored("i2", "Item 2. Properties", 800),
    ]
    .concat();
    let document = linked(&[("i1", "Item 1. Business"), ("i2", "Item 2")], &body);
    assert_eq!(end_of(&document)?, document.find("<div id=\"i2\">"));
    Ok(())
}

// kills next-same-item: an entry for a part of the same item does not end the section
#[test]
fn a_contents_entry_of_the_same_item_does_not_end_the_section() -> TestResult {
    let body = [
        anchored("i1", "Item 1. Business", 200),
        anchored("i1x", "Item 1. Business (continued)", 100),
        anchored("i1a", "Item 1A. Risk Factors", 300),
        anchored("i2", "Item 2. Properties", 600),
    ]
    .concat();
    let document = linked(
        &[
            ("i1", "Item 1. Business"),
            ("i1x", "Item 1. Business (continued)"),
            ("i1a", "Item 1A. Risk Factors"),
        ],
        &body,
    );
    assert_eq!(end_of(&document)?, document.find("<div id=\"i1a\">"));
    Ok(())
}

// kills next-before-start: a next entry whose anchor lies before the start is passed over
#[test]
fn a_next_entry_anchored_before_the_start_is_passed_over() -> TestResult {
    let body = [
        anchored("i1a", "Item 1A. Risk Factors", 100),
        anchored("i1", "Item 1. Business", 300),
        anchored("i2", "Item 2. Properties", 600),
    ]
    .concat();
    let document = linked(
        &[
            ("i1", "Item 1. Business"),
            ("i1a", "Item 1A. Risk Factors"),
            ("i2", "Item 2. Properties"),
        ],
        &body,
    );
    assert_eq!(end_of(&document)?, document.find("<div id=\"i2\">"));
    Ok(())
}

// kills rules-item-many, rules-item-repeat, rules-next-repeat, rules-whole-off
#[test]
fn a_rules_file_with_a_bad_item_a_repeated_directive_or_a_missing_heading_is_refused() {
    let read = |text: &str| Rules::parse(text).map(|_| ()).map_err(|why| why.line);
    assert_eq!(
        [
            read("form 10-K\nitem 1 2\nheading item 1 business\nnext 1a\n"),
            read("form 10-K\nitem 1\nitem 1\nheading item 1 business\nnext 1a\n"),
            read("form 10-K\nitem 1\nheading item 1 business\nnext 1a\nnext 2\n"),
            read("form 10-K\nitem 1\nnext 1a\n"),
            read("form 10-K\nitem 1\nheading item 1 business\nnext 1a\n"),
        ],
        [Err(2), Err(3), Err(5), Err(0), Ok(())]
    );
}

// kills tok-raw-not-skipped: script text is never a heading
#[test]
fn a_heading_inside_a_script_is_no_candidate() -> TestResult {
    let document = after("<div><script>Item 1. Business</script></div>");
    assert_eq!(start_of(&document)?, real_start(&document));
    Ok(())
}

// kills tok-comment-ok
#[test]
fn an_unterminated_comment_is_a_malformed_document() -> TestResult {
    let document = format!("{}<!-- never closed", after(""));
    assert_eq!(refusal_of(&document)?, Some(Refusal::MalformedDocument));
    Ok(())
}

// kills line-page-strip-off: a contents row of 15 words and its page is still a contents line
#[test]
fn contents_rows_of_15_words_and_a_page_count_toward_the_run() -> TestResult {
    let title = "one two three four five six seven eight nine ten eleven twelve thirteen";
    let rows: String = ["1A.", "1B.", "2.", "3."]
        .iter()
        .map(|number| format!("<p>Item {number} {title} 9</p>"))
        .collect();
    let document = after(&format!("<p>Item 1. Business</p>{rows}"));
    assert_eq!(start_of(&document)?, real_start(&document));
    Ok(())
}
