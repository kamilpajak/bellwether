"""The boundary classes on hand-written block lists. Offline: `python3 -B -m unittest discover -s probes/section_cut`.

No gate runs this file: `cargo test` compiles no Python (probes/README.md).
"""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import tempfile
import unittest

import boundary

PROSE = " ".join(["word"] * 40)
SHORT_PROSE = "We make and sell things."
TEN_K_CONTENTS = [
    "Item 1. Business 3",
    "Item 1A. Risk Factors 9",
    "Item 1B. Unresolved Staff Comments 20",
    "Item 2. Properties 21",
    "Item 3. Legal Proceedings 21",
    "Item 4. Mine Safety Disclosures 21",
    "Item 5. Market for Registrant's Common Equity 22",
    "Item 6. Reserved 23",
    "Item 7. Management's Discussion and Analysis 24",
]
HEADING = "Item 1. Business"
RISK = "Item 1A. Risk Factors"
STAFF = "Item 1B. Unresolved Staff Comments"
BOTH = "Items 1A and 1B. Risk Factors and Unresolved Staff Comments"
WIDTH = 100


def document(texts: list[str], first: int, after: int, form: str = "10-K") -> boundary.Document:
    """A document whose cut starts at block `first` and ends at block `after`."""
    blocks = [boundary.Block(index * WIDTH, index * WIDTH + len(text), text) for index, text in enumerate(texts)]
    return boundary.Document("d" * 64, form, "heading", first * WIDTH, after * WIDTH, blocks)


def start_of(texts: list[str], first: int, after: int, form: str = "10-K") -> boundary.Verdict:
    return boundary.classify(document(texts, first, after, form))[0]


def end_of(texts: list[str], first: int, after: int, form: str = "10-K") -> boundary.Verdict:
    return boundary.classify(document(texts, first, after, form))[1]


def body(*section: str) -> list[str]:
    """A contents list, then `PART I`, the section's blocks, and the two items after it."""
    return [*TEN_K_CONTENTS, "PART I", *section, RISK, PROSE, STAFF, PROSE]


FIRST = len(TEN_K_CONTENTS) + 1


class Start(unittest.TestCase):
    def test_the_heading_block_is_at_heading(self) -> None:
        verdict = start_of(body(HEADING, PROSE), FIRST, FIRST + 2)
        self.assertEqual((verdict.name, verdict.blocks), (boundary.AT_HEADING, 0))

    def test_a_contents_row_is_no_earlier_own_heading(self) -> None:
        self.assertFalse(start_of(body(HEADING, PROSE), FIRST, FIRST + 2).earlier_heading)

    def test_a_part_line_before_the_heading_is_still_at_heading(self) -> None:
        verdict = start_of(body(HEADING, PROSE), FIRST - 1, FIRST + 2)
        self.assertEqual((verdict.name, verdict.blocks), (boundary.AT_HEADING, 1))

    def test_a_contents_row_is_in_contents(self) -> None:
        self.assertEqual(start_of(body(HEADING, PROSE), 0, FIRST + 2).name, boundary.IN_CONTENTS)

    def test_a_block_between_two_contents_rows_is_in_contents(self) -> None:
        texts = [*TEN_K_CONTENTS[:4], "PART I continued", *TEN_K_CONTENTS[4:], HEADING, PROSE, RISK]
        self.assertEqual(start_of(texts, 4, 12).name, boundary.IN_CONTENTS)

    def test_prose_before_the_heading_is_before_heading(self) -> None:
        texts = [PROSE, HEADING, PROSE, RISK]
        verdict = start_of(texts, 0, 3)
        self.assertEqual((verdict.name, verdict.words), (boundary.BEFORE_HEADING, 40))

    def test_four_short_blocks_before_the_heading_are_not_furniture(self) -> None:
        texts = ["a", "b", "c", "d", HEADING, PROSE, RISK]
        self.assertEqual(start_of(texts, 0, 6).name, boundary.BEFORE_HEADING)

    def test_eleven_words_before_the_heading_are_not_furniture(self) -> None:
        texts = ["one two three four five six seven eight nine ten eleven", HEADING, PROSE, RISK]
        self.assertEqual(start_of(texts, 0, 3).name, boundary.BEFORE_HEADING)

    def test_ten_words_before_the_heading_are_furniture(self) -> None:
        texts = ["one two three four five six seven eight nine ten", HEADING, PROSE, RISK]
        self.assertEqual(start_of(texts, 0, 3).name, boundary.AT_HEADING)

    def test_three_short_blocks_before_the_heading_are_furniture(self) -> None:
        verdict = start_of(["a", "b", "c", HEADING, PROSE, RISK], 0, 5)
        self.assertEqual((verdict.name, verdict.blocks), (boundary.AT_HEADING, 3))

    def test_a_ten_kt_and_an_amendment_are_read_as_a_ten_k(self) -> None:
        for form in ("10-KT", "10-K/A", "10-KT/A"):
            with self.subTest(form):
                self.assertEqual(start_of(body(HEADING, PROSE), FIRST, FIRST + 2, form).name, boundary.AT_HEADING)

    def test_a_part_of_a_combined_heading_is_no_own_heading(self) -> None:
        texts = ["Items 1 and 2. Business and Properties", PROSE, "Item 2. Properties", PROSE, RISK]
        verdict = start_of(texts, 1, 4)
        self.assertEqual((verdict.name, verdict.words), (boundary.AFTER_HEADING, 0))

    def test_a_block_naming_two_items_is_named_by_its_first(self) -> None:
        texts = [HEADING, PROSE, BOTH, PROSE, PROSE, "Item 2. Properties"]
        self.assertEqual(start_of(texts, 3, 5).items, ("1a",))

    def test_another_item_heading_before_the_heading_is_not_furniture(self) -> None:
        texts = ["Item 15. Exhibits", HEADING, PROSE, RISK]
        self.assertEqual(start_of(texts, 0, 3).name, boundary.BEFORE_HEADING)

    def test_the_block_after_the_heading_is_after_heading_with_nothing_skipped(self) -> None:
        verdict = start_of(body(HEADING, PROSE, PROSE), FIRST + 1, FIRST + 3)
        self.assertEqual((verdict.name, verdict.words, verdict.items), (boundary.AFTER_HEADING, 0, ()))

    def test_text_between_the_heading_and_the_start_is_counted(self) -> None:
        verdict = start_of(body(HEADING, PROSE, PROSE), FIRST + 2, FIRST + 3)
        self.assertEqual((verdict.name, verdict.words), (boundary.AFTER_HEADING, 40))

    def test_a_start_at_the_next_item_names_it(self) -> None:
        texts = body(HEADING, PROSE)
        verdict = start_of(texts, FIRST + 3, FIRST + 4)
        self.assertEqual((verdict.name, verdict.items), (boundary.AFTER_HEADING, ("1a",)))

    def test_no_own_heading_anywhere_is_cannot_tell(self) -> None:
        verdict = start_of([PROSE, PROSE, RISK], 0, 2)
        self.assertEqual((verdict.name, verdict.why), (boundary.CANNOT_TELL, "no_own_heading"))

    def test_a_heading_before_and_a_far_one_after_is_cannot_tell(self) -> None:
        verdict = start_of([HEADING, PROSE, PROSE, HEADING, PROSE, RISK], 1, 5)
        self.assertEqual((verdict.name, verdict.why), (boundary.CANNOT_TELL, "heading_on_both_sides"))

    def test_a_span_holding_no_block_is_cannot_tell(self) -> None:
        verdict = start_of([HEADING, PROSE], 5, 6)
        self.assertEqual((verdict.name, verdict.why), (boundary.CANNOT_TELL, "no_block_in_span"))

    def test_an_earlier_own_heading_is_flagged_on_at_heading(self) -> None:
        verdict = start_of([HEADING, PROSE, HEADING, PROSE, RISK], 2, 4)
        self.assertEqual((verdict.name, verdict.earlier_heading), (boundary.AT_HEADING, True))

    def test_the_heading_right_after_the_contents_list_is_outside_the_cluster(self) -> None:
        texts = [*TEN_K_CONTENTS, HEADING, PROSE, RISK]
        self.assertEqual(start_of(texts, len(TEN_K_CONTENTS), len(TEN_K_CONTENTS) + 2).name, boundary.AT_HEADING)

    def test_seven_items_in_a_row_are_no_cluster(self) -> None:
        self.assertNotIn(True, boundary.contents(*readings([*TEN_K_CONTENTS[:7], PROSE])))

    def test_eight_items_in_a_row_are_a_cluster(self) -> None:
        self.assertEqual(boundary.contents(*readings([*TEN_K_CONTENTS[:8], PROSE])), [True] * 8 + [False])

    def test_a_contents_list_of_label_title_and_page_blocks_is_a_cluster(self) -> None:
        rows = [part for row in TEN_K_CONTENTS for part in (row.split(". ")[0] + ".", "Some Title Of The Item", "12")]
        texts = [*rows, PROSE, HEADING, PROSE, RISK]
        self.assertEqual(start_of(texts, 0, len(rows) + 3).name, boundary.IN_CONTENTS)

    def test_a_contents_list_of_label_and_exact_title_blocks_is_a_cluster(self) -> None:
        rows = [part for row in TEN_K_CONTENTS[:8] for part in row.rsplit(" ", 1)[0].split(". ", 1)]
        # The last block, `Reserved`, is no item block, so the cluster ends at the label before it.
        self.assertEqual(boundary.contents(*readings(rows)), [True] * 15 + [False])

    def test_three_blocks_between_two_rows_keep_the_cluster(self) -> None:
        rows = [part for row in TEN_K_CONTENTS for part in (row, "a", "b", "c")]
        self.assertNotIn(False, boundary.contents(*readings(rows))[:-3])

    def test_four_blocks_between_two_rows_end_the_cluster(self) -> None:
        rows = [part for row in TEN_K_CONTENTS for part in (row, "a", "b", "c", "d")]
        self.assertNotIn(True, boundary.contents(*readings(rows)))

    def test_a_long_block_between_two_rows_ends_the_cluster(self) -> None:
        rows = [part for row in TEN_K_CONTENTS for part in (row, PROSE)]
        self.assertNotIn(True, boundary.contents(*readings(rows)))

    def test_a_block_of_twenty_words_between_two_rows_keeps_the_cluster(self) -> None:
        rows = [part for row in TEN_K_CONTENTS for part in (row, " ".join(["word"] * boundary.SHORT_WORDS))]
        self.assertNotIn(False, boundary.contents(*readings(rows))[:-1])

    def test_an_item_named_twice_in_a_row_counts_once(self) -> None:
        rows = [TEN_K_CONTENTS[0], *TEN_K_CONTENTS[:7], PROSE]
        self.assertNotIn(True, boundary.contents(*readings(rows)))


def readings(texts: list[str]) -> tuple[list, list[int]]:
    read = boundary.Read(document(texts, 0, 1), boundary.TEN_K)
    return read.readings, read.counts


def items(text: str, after: str = "", rule: boundary.Rule = boundary.TEN_K) -> tuple | None:
    reading = boundary.read_items(boundary.words_of(text), text, boundary.words_of(after), rule)
    return None if reading is None else (reading.items, reading.by)


class ItemReading(unittest.TestCase):
    def test_a_label_with_a_title(self) -> None:
        self.assertEqual(items("ITEM 1A. RISK FACTORS"), (("1a",), boundary.LABEL))

    def test_a_glued_label(self) -> None:
        self.assertEqual(items("ITEM1. BUSINESS"), (("1",), boundary.LABEL))

    def test_a_letter_set_apart_before_its_title_joins(self) -> None:
        self.assertEqual(items("Item 1.A. Risk Factors"), (("1a",), boundary.LABEL))

    def test_a_letter_set_apart_before_another_title_is_a_part(self) -> None:
        self.assertEqual(items("Item 1. A. Overview of the Company"), (("1",), boundary.LABEL))

    def test_a_lone_label_takes_the_next_block_as_its_title(self) -> None:
        self.assertEqual(items("Item 4.A.", "Unresolved Staff Comments", boundary.TWENTY_F), (("4a",), boundary.LABEL))

    def test_a_twenty_f_part_stays_item_four(self) -> None:
        self.assertEqual(
            items("Item 4.A. History and Development of the Company", rule=boundary.TWENTY_F), (("4",), boundary.LABEL)
        )

    def test_a_letter_in_parentheses_is_a_part(self) -> None:
        self.assertEqual(items("Item 1(a). Risk Factors"), (("1",), boundary.LABEL))

    def test_a_combined_label_names_both_items(self) -> None:
        self.assertEqual(items("Items 1 and 2. Business and Properties"), (("1", "2"), boundary.LABEL))

    def test_a_part_line_before_the_label_is_dropped(self) -> None:
        self.assertEqual(items("PART I Item 1. Business"), (("1",), boundary.LABEL))

    def test_a_title_alone(self) -> None:
        self.assertEqual(items("RISK FACTORS"), (("1a",), boundary.TITLE))

    def test_a_title_with_a_number_and_a_page(self) -> None:
        self.assertEqual(items("1A. Risk Factors 12"), (("1a",), boundary.TITLE))

    def test_a_title_inside_a_sentence_is_no_item(self) -> None:
        self.assertIsNone(items("Risk factors that may affect us"))

    def test_a_label_inside_a_sentence_is_no_item(self) -> None:
        self.assertIsNone(items("See Item 1A. Risk Factors"))

    def test_every_listed_title_alone_names_its_items(self) -> None:
        listed = (
            (boundary.TEN_K, {
                "business": ("1",),
                "business and properties": ("1", "2"),
                "risk factors": ("1a",),
                "unresolved staff comments": ("1b",),
                "cybersecurity": ("1c",),
                "properties": ("2",),
                "legal proceedings": ("3",),
                "mine safety disclosures": ("4",),
            }),
            (boundary.TWENTY_F, {
                "information on the company": ("4",),
                "unresolved staff comments": ("4a",),
                "operating and financial review and prospects": ("5",),
            }),
        )
        for rule, titles in listed:
            self.assertEqual(len(rule.alone), len(titles))
            for title, named in titles.items():
                with self.subTest(title):
                    self.assertEqual(items(title.title(), rule=rule), (named, boundary.TITLE))

    def test_every_letter_set_apart_joins_before_its_title(self) -> None:
        listed = (
            (boundary.TEN_K, {
                "1a": "Risk Factors",
                "1b": "Unresolved Staff Comments",
                "1c": "Cybersecurity",
                "7a": "Quantitative and Qualitative Disclosures About Market Risk",
                "9a": "Controls and Procedures",
                "9b": "Other Information",
                "9c": "Disclosure Regarding Foreign Jurisdictions that Prevent Inspections",
            }),
            (boundary.TWENTY_F, {"4a": "Unresolved Staff Comments"}),
        )
        for rule, titles in listed:
            self.assertEqual(len(rule.titles), len(titles))
            for item, title in titles.items():
                with self.subTest(item):
                    label = f"Item {item[0]}.{item[1].upper()}. {title}"
                    self.assertEqual(items(label, rule=rule), ((item,), boundary.LABEL))

    def test_a_page_number_holds_at_most_three_digits(self) -> None:
        self.assertEqual(items("Risk Factors 123"), (("1a",), boundary.TITLE))
        self.assertIsNone(items("Risk Factors 1234"))

    def test_a_one_word_title_with_a_page_number(self) -> None:
        self.assertEqual(items("Properties 21"), (("2",), boundary.TITLE))

    def test_an_item_number_holds_at_most_two_digits(self) -> None:
        self.assertIsNone(items("Item 601. Exhibits"))

    def test_a_glued_combined_label_names_both_items(self) -> None:
        self.assertEqual(items("Items1 and 2. Business and Properties"), (("1", "2"), boundary.LABEL))

    def test_a_number_after_a_single_item_is_no_second_item(self) -> None:
        self.assertEqual(items("Item 1. 12 Month Review"), (("1",), boundary.LABEL))
        self.assertEqual(items("Items 1, 2. Business and Properties"), (("1", "2"), boundary.LABEL))

    def test_a_block_holding_no_word_is_no_item(self) -> None:
        self.assertIsNone(items("—"))

    def test_twenty_words_are_read_and_twenty_one_are_not(self) -> None:
        label = "Item 5. "
        self.assertIsNotNone(items(label + " ".join(["w"] * 18)))
        self.assertIsNone(items(label + " ".join(["w"] * 19)))


class End(unittest.TestCase):
    def test_the_next_item_heading_is_at_next_item(self) -> None:
        verdict = end_of(body(HEADING, PROSE), FIRST, FIRST + 2)
        self.assertEqual(
            (verdict.name, verdict.items, verdict.blocks, verdict.by), (boundary.AT_NEXT_ITEM, ("1a",), 0, boundary.LABEL)
        )

    def test_a_page_line_before_the_next_heading_is_still_at_next_item(self) -> None:
        texts = [HEADING, PROSE, "12", "Table of Contents", RISK, PROSE]
        verdict = end_of(texts, 0, 2)
        self.assertEqual((verdict.name, verdict.blocks), (boundary.AT_NEXT_ITEM, 2))

    def test_a_labelled_heading_inside_the_span_is_runs_through(self) -> None:
        texts = body(HEADING, PROSE)
        verdict = end_of(texts, FIRST, FIRST + 4)
        self.assertEqual(
            (verdict.name, verdict.items, verdict.by, verdict.words, verdict.stratum),
            (boundary.RUNS_THROUGH, ("1a",), boundary.LABEL, 44, boundary.RUNS_THROUGH_LABEL),
        )

    def test_every_heading_run_through_is_named_in_order(self) -> None:
        texts = [HEADING, PROSE, RISK, PROSE, STAFF, "None.", "Item 2. Properties", PROSE]
        verdict = end_of(texts, 0, 6)
        self.assertEqual((verdict.items, verdict.words), (("1a", "1b"), 50))

    def test_a_heading_run_through_that_names_two_items_is_named_by_its_first(self) -> None:
        texts = [HEADING, PROSE, BOTH, PROSE, "Item 2. Properties"]
        self.assertEqual(end_of(texts, 0, 4).items, ("1a",))

    def test_another_item_heading_at_the_start_is_not_run_through(self) -> None:
        verdict = end_of(body(HEADING, PROSE), FIRST + 2, FIRST + 4)
        self.assertEqual((verdict.name, verdict.items), (boundary.AT_NEXT_ITEM, ("1b",)))

    def test_a_combined_row_of_the_contents_list_holds_no_item(self) -> None:
        rows = ["Items 1 and 2. Business and Properties 3", *TEN_K_CONTENTS[1:3], *TEN_K_CONTENTS[4:]]
        texts = [*rows, HEADING, PROSE, "Item 2. Properties", PROSE, "Item 3. Legal Proceedings"]
        verdict = end_of(texts, len(rows), len(rows) + 4)
        self.assertEqual((verdict.name, verdict.items), (boundary.RUNS_THROUGH, ("2",)))

    def test_a_title_alone_inside_the_span_is_runs_through_by_title(self) -> None:
        texts = [HEADING, PROSE, "RISK FACTORS", PROSE, "Item 2. Properties", PROSE]
        verdict = end_of(texts, 0, 4)
        self.assertEqual((verdict.name, verdict.by, verdict.stratum), (boundary.RUNS_THROUGH, boundary.TITLE, boundary.RUNS_THROUGH_TITLE))

    def test_a_part_of_the_own_item_is_not_run_through(self) -> None:
        texts = [HEADING, "Item 1(a). General Development of Business", PROSE, RISK, PROSE]
        self.assertEqual(end_of(texts, 0, 3).name, boundary.AT_NEXT_ITEM)

    def test_a_twenty_f_part_is_not_run_through(self) -> None:
        texts = ["Item 4. Information on the Company", "Item 4.A. History and Development of the Company", PROSE, "Item 5. Operating and Financial Review and Prospects"]
        verdict = end_of(texts, 0, 3, "20-F")
        self.assertEqual((verdict.name, verdict.items), (boundary.AT_NEXT_ITEM, ("5",)))

    def test_a_twenty_f_staff_comments_heading_is_run_through(self) -> None:
        texts = ["Item 4. Information on the Company", PROSE, "Item 4.A. Unresolved Staff Comments", "None.", "Item 5. Operating and Financial Review and Prospects"]
        verdict = end_of(texts, 0, 4, "20-F/A")
        self.assertEqual((verdict.name, verdict.items, verdict.words), (boundary.RUNS_THROUGH, ("4a",), 7))

    def test_prose_at_the_end_with_a_heading_far_after_is_stops_early(self) -> None:
        texts = [HEADING, PROSE, PROSE, PROSE, RISK]
        verdict = end_of(texts, 0, 2)
        self.assertEqual((verdict.name, verdict.items, verdict.words), (boundary.STOPS_EARLY, ("1a",), 80))

    def test_no_later_item_heading_is_cannot_tell(self) -> None:
        verdict = end_of([HEADING, PROSE, PROSE], 0, 2)
        self.assertEqual((verdict.name, verdict.why), (boundary.CANNOT_TELL, "no_later_item_heading"))

    def test_a_combined_heading_holds_item_two(self) -> None:
        texts = ["Items 1 and 2. Business and Properties", PROSE, "Properties", PROSE, RISK, PROSE]
        self.assertEqual(end_of(texts, 0, 4).name, boundary.AT_NEXT_ITEM)

    def test_item_two_ends_a_section_that_is_not_combined(self) -> None:
        texts = [HEADING, PROSE, "Item 2. Properties", PROSE, "Item 3. Legal Proceedings"]
        self.assertEqual(end_of(texts, 0, 4).items, ("2",))

    def test_a_contents_row_inside_the_span_is_not_run_through(self) -> None:
        texts = [HEADING, *TEN_K_CONTENTS[1:], PROSE, RISK, PROSE]
        self.assertEqual(end_of(texts, 0, len(TEN_K_CONTENTS) + 1).name, boundary.AT_NEXT_ITEM)

    def test_headings_before_the_own_heading_are_not_run_through(self) -> None:
        texts = [PROSE, "Item 15. Exhibits", PROSE, HEADING, PROSE, RISK]
        self.assertEqual(end_of(texts, 0, 5).name, boundary.AT_NEXT_ITEM)


def write_export(root: pathlib.Path, documents: list[tuple[str, boundary.Document | str]]) -> None:
    """An export directory: a `Document` is a cut, a string is a refusal's name."""
    (root / boundary.BLOCKS).mkdir()
    lines = [f"{boundary.EXPORT_SCHEMA}\t{'e' * 64}"]
    for digest, held in documents:
        if isinstance(held, str):
            lines.append(f"{digest}\t10-K\trefused\t{held}\t\t\t")
            continue
        lines.append(f"{digest}\t{held.form}\tcut\t\t{held.method}\t{held.start}\t{held.end}")
        blocks = "".join(f"{block.start}\t{block.end}\t{block.text}\n" for block in held.blocks)
        (root / boundary.BLOCKS / f"{digest}.tsv").write_text(blocks)
    (root / boundary.INDEX).write_text("\n".join(lines) + "\n")


def digest(index: int) -> str:
    return f"{index:064x}"


class Report(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = pathlib.Path(self.directory.name)
        right = body(HEADING, PROSE)
        self.documents = [(digest(index), document(right, FIRST, FIRST + 2)) for index in range(25)]
        self.documents.append((digest(100), document(right, FIRST, FIRST + 4)))
        twenty_f = ["Item 4. Information on the Company", PROSE, "Item 5. Operating and Financial Review and Prospects"]
        self.documents.append((digest(101), document(twenty_f, 0, 2, "20-F")))
        self.documents.append((digest(102), "heading_not_found"))
        write_export(self.root, self.documents)

    def test_rows_count_each_class_per_family_and_method(self) -> None:
        result = boundary.report(self.root, None, None)
        row = next(row for row in result["rows"] if (row["family"], row["method"]) == ("10-K", "heading"))
        self.assertEqual(
            (row["cuts"], row["start"][boundary.AT_HEADING], row["end"][boundary.AT_NEXT_ITEM], row["end"][boundary.RUNS_THROUGH_LABEL]),
            (26, 26, 25, 1),
        )

    def test_a_run_through_is_reported_under_its_reading(self) -> None:
        result = boundary.report(self.root, None, None)
        row = next(row for row in result["rows"] if (row["family"], row["method"]) == ("10-K", "heading"))
        through = row["runs_through"]
        self.assertEqual(
            (through[boundary.LABEL]["items"], through[boundary.LABEL]["words_from_the_first_to_the_end"]["at_most_50"], through[boundary.TITLE]["items"]),
            ({"1a": 1}, 1, {}),
        )

    def test_the_details_of_the_right_classes(self) -> None:
        result = boundary.report(self.root, None, None)
        row = next(row for row in result["rows"] if (row["family"], row["method"]) == (boundary.ALL, "heading"))
        self.assertEqual(
            (row["at_heading"], row["at_next_item"]),
            (
                {"blocks_before_the_heading": {"none": 27, "one_to_three": 0}, "another_own_heading_earlier": 0},
                {"item": {"1a": 25, "5": 1}, "blocks_before_its_heading": {"none": 26, "one_to_three": 0}},
            ),
        )

    def test_a_block_holding_no_word_is_not_read(self) -> None:
        held = document(["***", "—", HEADING, PROSE, RISK], 0, 4)
        other = self.root / "other"
        other.mkdir()
        write_export(other, [(digest(0), held)])
        _, _, entries = boundary.read_index(other)
        self.assertEqual(len(boundary.read_document(other, entries[0]).blocks), 3)

    def test_a_reading_that_is_no_class_is_refused_by_name(self) -> None:
        path = self.readings(0)
        path.write_text(path.read_text().replace(boundary.AT_HEADING, "at_the_heading", 1))
        self.assertEqual(refusal(lambda: boundary.report(self.root, path, None)), ("readings_class", boundary.EXIT_USAGE))

    def test_the_all_row_sums_the_families(self) -> None:
        result = boundary.report(self.root, None, None)
        row = next(row for row in result["rows"] if (row["family"], row["method"]) == (boundary.ALL, boundary.ALL))
        self.assertEqual((row["cuts"], result["cuts"], result["documents"]), (27, 27, 28))

    def test_a_refusal_is_counted_and_not_classified(self) -> None:
        result = boundary.report(self.root, None, None)
        self.assertEqual(result["not_classified"], {"10-K": {"heading_not_found": 1}})

    def test_the_sample_takes_twenty_of_a_right_class_and_all_of_a_small_one(self) -> None:
        result = boundary.report(self.root, None, None)
        drawn = {(row["boundary"], row["stratum"]): row["drawn"] for row in result["sample"]["drawn"]}
        self.assertEqual(
            (drawn[(boundary.END, boundary.AT_NEXT_ITEM)], drawn[(boundary.END, boundary.RUNS_THROUGH_LABEL)]), (20, 1)
        )

    def test_the_sample_order_is_the_seeded_hash(self) -> None:
        strata = {(boundary.START, boundary.IN_CONTENTS): [digest(index) for index in range(40)]}
        drawn = boundary.draw(strata)[(boundary.START, boundary.IN_CONTENTS)]
        keys = [boundary.sample_key(boundary.START, each) for each in drawn]
        every = sorted(boundary.sample_key(boundary.START, digest(index)) for index in range(40))
        self.assertEqual((keys, len(keys)), (every[:10], 10))

    def test_the_sample_key_is_fixed(self) -> None:
        self.assertEqual(
            boundary.sample_key(boundary.START, "ab"),
            "351adf8b360a0f2b33b0dfb0a578f1b013fc15fe6acbad4525de518a41822fa5",
        )

    def readings(self, wrong: int) -> pathlib.Path:
        result = boundary.report(self.root, None, None)
        self.assertTrue(result["sample"]["drawn"])
        strata: dict = {}
        classes: dict = {}
        for name, held in self.documents:
            if isinstance(held, str):
                continue
            start, end, _ = boundary.classify(held)
            for where, verdict in ((boundary.START, start), (boundary.END, end)):
                strata.setdefault((where, verdict.stratum), []).append(name)
                classes[(where, name)] = verdict.name
        lines = []
        for (where, stratum), names in sorted(boundary.draw(strata).items()):
            for name in names:
                flip = where == boundary.END and stratum == boundary.AT_NEXT_ITEM and wrong > 0
                wrong -= flip
                lines.append(f"{where}\t{name}\t{boundary.STOPS_EARLY if flip else classes[(where, name)]}")
        path = self.root / "readings.tsv"
        path.write_text("\n".join(lines) + "\n")
        return path

    def test_readings_that_agree_give_no_disagreement(self) -> None:
        result = boundary.report(self.root, self.readings(0), None)
        self.assertEqual(result["sample"]["readings"]["weighted_disagreement"], {boundary.START: 0.0, boundary.END: 0.0})

    def test_disagreement_is_weighted_by_the_stratum_size(self) -> None:
        result = boundary.report(self.root, self.readings(5), None)
        # 26 of the 27 ends are at_next_item; 5 of the 20 read are read otherwise.
        self.assertEqual(result["sample"]["readings"]["weighted_disagreement"][boundary.END], round(26 / 27 * 5 / 20, 4))

    def test_a_missing_reading_is_refused_by_name(self) -> None:
        path = self.readings(0)
        path.write_text("\n".join(path.read_text().splitlines()[1:]) + "\n")
        self.assertEqual(refusal(lambda: boundary.report(self.root, path, None)), ("readings_incomplete", boundary.EXIT_USAGE))

    def test_another_schema_is_refused_by_name(self) -> None:
        (self.root / boundary.INDEX).write_text("other/1\tx\n")
        self.assertEqual(refusal(lambda: boundary.report(self.root, None, None)), ("export_schema", boundary.EXIT_USAGE))

    def test_a_missing_export_is_refused_by_name(self) -> None:
        self.assertEqual(
            refusal(lambda: boundary.report(self.root / "absent", None, None)), ("export_missing", boundary.EXIT_NOT_FOUND)
        )

    def test_the_sheet_holds_each_drawn_boundary_once(self) -> None:
        path = self.root / "sheet.txt"
        result = boundary.report(self.root, None, path)
        drawn = sum(row["drawn"] for row in result["sample"]["drawn"])
        self.assertEqual(sum(line.startswith("## ") for line in path.read_text().splitlines()), drawn)

    def test_the_human_table_names_every_row(self) -> None:
        result = boundary.report(self.root, None, None)
        text = boundary.human(result)
        self.assertTrue(all(f"{row['family']} {row['method']}" in text for row in result["rows"]))

    def test_the_result_is_one_json_value_holding_no_digest(self) -> None:
        text = json.dumps(boundary.report(self.root, None, None))
        self.assertFalse(any(name in text for name, _ in self.documents))


class Details(unittest.TestCase):
    def row(self, *pairs: tuple[boundary.Verdict, boundary.Verdict]) -> dict:
        row = boundary.Row()
        for start, end in pairs:
            row.add(start, end)
        return row.result("10-K", "heading")

    def test_a_tail_is_binned_at_fifty_and_five_hundred_words(self) -> None:
        right = boundary.Verdict(boundary.AT_HEADING, blocks=0)
        through = [boundary.Verdict(boundary.RUNS_THROUGH, items=("1a",), by=boundary.LABEL, words=words) for words in (50, 51, 500, 501)]
        result = self.row(*((right, end) for end in through))
        self.assertEqual(
            result["runs_through"][boundary.LABEL]["words_from_the_first_to_the_end"],
            {"at_most_50": 1, "51_to_500": 2, "over_500": 1},
        )

    def test_skipped_words_are_binned_at_none_and_fifty(self) -> None:
        end = boundary.Verdict(boundary.AT_NEXT_ITEM, items=("1a",), blocks=0)
        starts = [boundary.Verdict(boundary.AFTER_HEADING, words=words) for words in (0, 1, 50, 51)]
        starts.append(boundary.Verdict(boundary.AFTER_HEADING, words=51, items=("1a",)))
        result = self.row(*((start, end) for start in starts))
        self.assertEqual(
            result["after_heading"], {"words_skipped": {"none": 1, "at_most_50": 2, "over_50": 2}, "past_another_item_heading": 1}
        )

    def test_the_middle_of_three_is_the_median(self) -> None:
        end = boundary.Verdict(boundary.STOPS_EARLY, items=("1a",), words=7)
        starts = [boundary.Verdict(boundary.BEFORE_HEADING, words=words, blocks=4) for words in (1, 2, 30)]
        result = self.row(*((start, end) for start in starts))
        self.assertEqual(result["before_heading"]["words_before_the_heading"], {"min": 1, "median": 2, "max": 30})


def refusal(call) -> tuple[str, int]:
    stderr = io.StringIO()
    with contextlib.redirect_stderr(stderr):
        try:
            call()
        except SystemExit as stopped:
            return json.loads(stderr.getvalue())["error"]["code"], int(stopped.code)
    return "", 0


if __name__ == "__main__":
    unittest.main()
