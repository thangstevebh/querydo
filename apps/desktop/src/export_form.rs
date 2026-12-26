//! The fields Export Result and Export Tables share: the format, its options, and how the rows lie
//! in files.

use std::num::NonZeroU64;
use std::path::Path;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_export::FileOptions;
use qd_store::{ExportChoices, ExportFormat};
use rust_i18n::t;

use crate::dialog;
use crate::export::display_name;
use crate::result::count;
use crate::theme::{TEXT_SM, color, tokens};
use crate::ui::segmented::Segmented;
use crate::ui::toggle::Checkbox;
use crate::ui::{self, Size};

const FEWEST_ROWS: u64 = 1_000;
const MOST_ROWS: u64 = 1_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Delimiter,
    Null,
    SplitRows,
    Table,
    /// The result cannot be written as INSERT statements: a column twice, without a name.
    Columns,
}

/// What keeps the dialog from exporting, and the field that says it.
pub type Problem = (Field, SharedString);

pub fn problem_of(problem: Option<&Problem>, field: Field) -> Option<SharedString> {
    problem
        .filter(|(at, _)| *at == field)
        .map(|(_, text)| text.clone())
}

/// A dialog with the fields of a [`Form`].
pub trait WithForm: Sized + 'static {
    fn form(&mut self) -> &mut Form;

    /// After a field changed.
    fn form_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }
}

pub struct Form {
    pub format: ExportFormat,
    header: bool,
    bom: bool,
    delimiter: Entity<InputState>,
    csv_null: Entity<InputState>,
    tsv_null: Entity<InputState>,
    pub one_row: bool,
    gzip: bool,
    split: bool,
    split_rows: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl Form {
    pub fn new<V: WithForm>(
        choices: &ExportChoices,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        let mut field = |text: String| cx.new(|cx| InputState::new(window, cx).default_value(text));
        let delimiter = field(choices.delimiter.to_string());
        let csv_null = field(choices.csv_null.clone());
        let tsv_null = field(choices.tsv_null.clone());
        let split_rows = field(count(choices.split_rows as usize));
        let subscriptions = [&delimiter, &csv_null, &tsv_null, &split_rows]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.form_changed(cx);
                    }
                })
            })
            .collect();
        Self {
            format: choices.format,
            header: choices.header,
            bom: choices.bom,
            delimiter,
            csv_null,
            tsv_null,
            one_row: choices.insert_one_row,
            gzip: choices.gzip,
            split: choices.split,
            split_rows,
            _subscriptions: subscriptions,
        }
    }

    pub fn choices(&self, cx: &App) -> Result<ExportChoices, Problem> {
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        checked(
            ExportChoices {
                format: self.format,
                header: self.header,
                csv_null: text(&self.csv_null),
                tsv_null: text(&self.tsv_null),
                bom: self.bom,
                insert_one_row: self.one_row,
                gzip: self.gzip,
                split: self.split,
                ..ExportChoices::default()
            },
            &text(&self.delimiter),
            &text(&self.split_rows),
        )
    }

    /// `insert`: the rows can go to SQL INSERT. `hint`: what the file has in the format chosen.
    pub fn format_field<V: WithForm>(
        &self,
        insert: bool,
        hint: Option<SharedString>,
        cx: &mut Context<V>,
    ) -> Div {
        const FORMATS: [ExportFormat; 5] = [
            ExportFormat::Csv,
            ExportFormat::Tsv,
            ExportFormat::Json,
            ExportFormat::JsonLines,
            ExportFormat::Insert,
        ];
        let selected = FORMATS
            .iter()
            .position(|format| *format == self.format)
            .unwrap_or_default();
        let choice = Segmented::new(
            "export-format",
            selected,
            dialog::background(cx),
            ui::listen_with(cx, |this: &mut V, ix: usize, _, cx| {
                this.form().format = FORMATS[ix];
                this.form_changed(cx);
            }),
        )
        .choice("format-csv", t!("export.csv"))
        .choice("format-tsv", t!("export.tsv"))
        .choice("format-json", t!("export.json"))
        .choice("format-jsonl", t!("export.jsonl"));
        let choice = match insert {
            true => choice.choice("format-insert", t!("export.insert")),
            false => choice,
        };
        let hint = hint.map(|hint| note("export-format-hint", hint, tokens(cx).fg2));
        let choice = v_flex().items_start().child(choice).children(hint);
        ui::field::field(t!("export.format"), choice, cx)
    }

    /// The options of the format chosen, then `more` of them; JSON has none of its own.
    pub fn option_fields<V: WithForm>(
        &self,
        problem: Option<&Problem>,
        more: Option<AnyElement>,
        cx: &mut Context<V>,
    ) -> Vec<Div> {
        let tokens = tokens(cx);
        let csv = self.format == ExportFormat::Csv;
        let mut fields = Vec::new();
        if csv {
            fields.push(ui::field::field(
                t!("export.delimiter"),
                v_flex()
                    .child(div().w(px(60.)).child(ui::input::input(
                        &self.delimiter,
                        "export-delimiter",
                        Size::Regular,
                    )))
                    .children(
                        problem_of(problem, Field::Delimiter)
                            .map(|text| note("export-delimiter-problem", text, tokens.err)),
                    ),
                cx,
            ));
        }
        if csv || self.format == ExportFormat::Tsv {
            let null = if csv { &self.csv_null } else { &self.tsv_null };
            let under = match problem_of(problem, Field::Null) {
                Some(text) => note("export-null-problem", text, tokens.err),
                None => note(
                    "export-null-hint",
                    t!("export.null_hint").into(),
                    tokens.fg2,
                ),
            };
            fields.push(ui::field::field(
                t!("export.null_as"),
                v_flex()
                    .child(div().w(px(160.)).child(ui::input::input(
                        null,
                        "export-null",
                        Size::Regular,
                    )))
                    .child(under),
                cx,
            ));
            let header = check(
                "export-header",
                t!("export.header").into(),
                self.header,
                |this: &mut V| this.form().header ^= true,
                cx,
            );
            let bom = csv.then(|| {
                check(
                    "export-bom",
                    t!("export.bom").into(),
                    self.bom,
                    |this: &mut V| this.form().bom ^= true,
                    cx,
                )
            });
            fields.push(ui::field::field_24(
                t!("export.options"),
                v_flex()
                    .items_start()
                    .child(header)
                    .children(bom)
                    .children(more),
                cx,
            ));
        } else if let Some(more) = more {
            fields.push(ui::field::field_24(t!("export.options"), more, cx));
        }
        if self.format == ExportFormat::Insert {
            let one_row = check(
                "export-one-row",
                t!("export.one_row").into(),
                self.one_row,
                |this: &mut V| this.form().one_row ^= true,
                cx,
            );
            fields.push(ui::field::field_24(
                t!("export.options"),
                v_flex().items_start().child(one_row).child(note(
                    "export-one-row-hint",
                    t!("export.one_row_hint").into(),
                    tokens.fg2,
                )),
                cx,
            ));
        }
        fields
    }

    /// Gzip, and a file for every so many rows; `hint` is the line of what it writes.
    pub fn files_field<V: WithForm>(
        &self,
        problem: Option<&Problem>,
        hint: Option<SharedString>,
        cx: &mut Context<V>,
    ) -> Div {
        let tokens = tokens(cx);
        let gzip = check(
            "export-gzip",
            t!("export.gzip").into(),
            self.gzip,
            |this: &mut V| this.form().gzip ^= true,
            cx,
        );
        let split = check(
            "export-split",
            t!("export.split").into(),
            self.split,
            |this: &mut V| this.form().split ^= true,
            cx,
        );
        let problem = problem_of(problem, Field::SplitRows);
        let mut rows = ui::input::input(&self.split_rows, "export-split-rows", Size::Small)
            .disabled(!self.split);
        if problem.is_some() {
            rows = rows.focus_bordered(false).border_color(color(tokens.err));
        }
        let under = problem
            .map(|text| note("export-split-problem", text, tokens.err))
            .or_else(|| hint.map(|text| note("export-files-hint", text, tokens.fg2)));
        ui::field::field_24(
            t!("export.files"),
            v_flex()
                .items_start()
                .child(gzip)
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(split)
                        .child(
                            div()
                                .w(px(96.))
                                .when(!self.split, |field| field.opacity(0.45))
                                .child(rows),
                        )
                        .child(t!("export.split_rows").to_string()),
                )
                .children(under),
            cx,
        )
    }
}

fn check<V: WithForm>(
    id: &'static str,
    label: SharedString,
    on: bool,
    flip: fn(&mut V),
    cx: &mut Context<V>,
) -> Checkbox {
    Checkbox::new(
        id,
        label,
        on,
        dialog::background(cx),
        ui::listen(cx, move |this: &mut V, _, cx| {
            flip(this);
            this.form_changed(cx);
        }),
    )
}

/// The line under a field: what it does, or what is wrong with it.
pub fn note(id: &'static str, text: SharedString, tone_color: u32) -> AnyElement {
    div()
        .id(id)
        .mt(px(3.))
        .text_size(px(TEXT_SM))
        .text_color(color(tone_color))
        .test_support()
        .aria_label(text.clone())
        .child(text)
        .into_any_element()
}

/// `choices` with the delimiter and the rows of each file as typed, or what is wrong, as `qd`
/// refuses it (`CsvSink`, `TsvSink`). What the choices do not use is not kept when it is wrong:
/// the default is.
fn checked(
    mut choices: ExportChoices,
    delimiter: &str,
    split_rows: &str,
) -> Result<ExportChoices, Problem> {
    let mut chars = delimiter.chars();
    let delimiter = match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii() && !matches!(c, '"' | '\r' | '\n') => Some(c),
        _ => None,
    };
    match choices.format {
        ExportFormat::Csv => {
            let Some(delimiter) = delimiter else {
                return Err((Field::Delimiter, t!("export.bad_delimiter").into()));
            };
            if choices
                .csv_null
                .chars()
                .any(|c| c == delimiter || matches!(c, '"' | '\r' | '\n'))
            {
                return Err((Field::Null, t!("export.bad_csv_null").into()));
            }
        }
        ExportFormat::Tsv => {
            if choices
                .tsv_null
                .chars()
                .any(|c| matches!(c, '\t' | '\r' | '\n'))
            {
                return Err((Field::Null, t!("export.bad_tsv_null").into()));
            }
        }
        ExportFormat::Json | ExportFormat::JsonLines | ExportFormat::Insert => {}
    }
    if let Some(delimiter) = delimiter {
        choices.delimiter = delimiter;
    }
    match rows_of(split_rows) {
        Some(rows) => choices.split_rows = rows,
        None if choices.split => {
            let problem = t!(
                "export.bad_split_rows",
                fewest = count(FEWEST_ROWS as usize),
                most = count(MOST_ROWS as usize)
            );
            return Err((Field::SplitRows, problem.into()));
        }
        None => {}
    }
    Ok(choices)
}

/// `1,000,000` or `1000000`.
fn rows_of(text: &str) -> Option<u64> {
    let digits: String = text
        .chars()
        .filter(|c| !matches!(c, ',' | '_') && !c.is_whitespace())
        .collect();
    let digits_only = digits.bytes().all(|b| b.is_ascii_digit());
    digits
        .parse()
        .ok()
        .filter(|rows| digits_only && (FEWEST_ROWS..=MOST_ROWS).contains(rows))
}

pub fn file_options(choices: &ExportChoices) -> FileOptions {
    FileOptions {
        gzip: choices.gzip,
        split_rows: NonZeroU64::new(choices.split_rows).filter(|_| choices.split),
    }
}

/// The names of the first two files an export to `name` writes when it splits.
pub fn first_two(name: &str, options: FileOptions) -> [String; 2] {
    [1, 2].map(|number| display_name(&options.file(Path::new(name), number)))
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use qd_export::FileOptions;
    use qd_store::{ExportChoices, ExportFormat};

    use super::{Field, checked, file_options, first_two, rows_of};

    #[test]
    fn options_are_refused_as_qd_refuses_them() {
        let csv = ExportChoices::default();
        let checked =
            |choices: ExportChoices, delimiter: &str| checked(choices, delimiter, "1,000,000");
        let refused = |choices: &ExportChoices, delimiter: &str| {
            checked(choices.clone(), delimiter)
                .err()
                .map(|(field, _)| field)
        };
        for bad in ["", "ab", "\"", "\n", "\r", "é"] {
            assert_eq!(refused(&csv, bad), Some(Field::Delimiter), "{bad:?}");
        }
        let kept = checked(csv.clone(), ";").unwrap();
        assert_eq!(kept.delimiter, ';');
        assert_eq!(checked(csv.clone(), "\t").unwrap().delimiter, '\t');
        for null in ["a;b", "\"", "a\nb", "\r"] {
            let choices = ExportChoices {
                csv_null: null.into(),
                ..csv.clone()
            };
            assert_eq!(refused(&choices, ";"), Some(Field::Null), "{null:?}");
        }
        let comma = ExportChoices {
            csv_null: "a,b".into(),
            ..csv.clone()
        };
        assert_eq!(refused(&comma, ","), Some(Field::Null));
        assert_eq!(refused(&comma, ";"), None);
        let (_, text) = checked(comma, ",").unwrap_err();
        assert_eq!(
            text,
            "The NULL text cannot hold the delimiter, a double quote or a line break."
        );
        let (_, text) = checked(csv.clone(), "ab").unwrap_err();
        assert_eq!(text, "Use one ASCII character other than a double quote.");

        let tsv = ExportChoices {
            format: ExportFormat::Tsv,
            csv_null: "\"".into(),
            ..csv.clone()
        };
        let kept = checked(tsv.clone(), "ab").unwrap();
        assert_eq!(kept.delimiter, ',', "a bad delimiter is not kept");
        for null in ["a\tb", "a\nb", "\r"] {
            let choices = ExportChoices {
                tsv_null: null.into(),
                ..tsv.clone()
            };
            let (field, text) = checked(choices, ",").unwrap_err();
            assert_eq!(field, Field::Null, "{null:?}");
            assert_eq!(text, "The NULL text cannot hold a tab or a line break.");
        }
        let json = ExportChoices {
            format: ExportFormat::Json,
            tsv_null: "\t".into(),
            csv_null: "\"".into(),
            ..csv
        };
        assert!(checked(json.clone(), "").is_ok());
        assert!(
            checked(
                ExportChoices {
                    format: ExportFormat::JsonLines,
                    ..json
                },
                "ab"
            )
            .is_ok()
        );
    }

    #[test]
    fn the_rows_of_each_file_are_read_as_written_by_people() {
        for (text, rows) in [
            ("1,000,000", Some(1_000_000)),
            (" 250000 ", Some(250_000)),
            ("10 000", Some(10_000)),
            ("10_000", Some(10_000)),
            ("1000", Some(1_000)),
            ("1,000,000,000", Some(1_000_000_000)),
            ("999", None),
            ("1000000001", None),
            ("99999999999999999999999", None),
            ("", None),
            ("1.5", None),
            ("1.000.000", None),
            ("+1000", None),
            ("-1000", None),
            ("1e6", None),
            ("many", None),
        ] {
            assert_eq!(rows_of(text), rows, "{text:?}");
        }
    }

    #[test]
    fn a_wrong_number_of_rows_matters_only_when_the_file_splits() {
        let split = ExportChoices {
            split: true,
            ..ExportChoices::default()
        };
        let (field, text) = checked(split.clone(), ",", "10").unwrap_err();
        assert_eq!(field, Field::SplitRows);
        assert_eq!(text, "Use a number of rows from 1,000 to 1,000,000,000.");
        assert_eq!(checked(split, ",", "5000").unwrap().split_rows, 5_000);
        let whole = checked(ExportChoices::default(), ",", "10").unwrap();
        assert_eq!(whole.split_rows, 1_000_000, "a bad number is not kept");
        let whole = checked(ExportChoices::default(), ",", "2,000").unwrap();
        assert_eq!(whole.split_rows, 2_000, "a good one is");
        assert_eq!(file_options(&whole), FileOptions::default());
    }

    #[test]
    fn the_hint_names_the_first_files() {
        let options = file_options(&ExportChoices {
            gzip: true,
            split: true,
            split_rows: 5_000,
            ..ExportChoices::default()
        });
        assert_eq!(options.split_rows, NonZeroU64::new(5_000));
        assert_eq!(
            first_two("orders.csv", options),
            ["orders-001.csv.gz", "orders-002.csv.gz"]
        );
    }
}
