//! Text that wraps: a number keeps its unit on its line.

const UNITS: [&str; 6] = ["ms", "s", "KB", "MB", "GB", "TB"];

/// `text` with a no-break space between a number and its unit (`3.0 s`, `85.2 MB`). GPUI breaks
/// lines by Unicode's rules (UAX #14), which never break at one: the line breaks before the
/// number instead of leaving the unit alone on the next.
pub fn keep_units(text: &str) -> String {
    let mut kept = String::with_capacity(text.len() + 1);
    for (at, c) in text.char_indices() {
        let parts_unit = c == ' '
            && text[..at].ends_with(|c: char| c.is_ascii_digit())
            && UNITS.contains(&unit_at(&text[at + 1..]));
        kept.push(if parts_unit { '\u{a0}' } else { c });
    }
    kept
}

fn unit_at(text: &str) -> &str {
    text.split(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | ';' | ':' | ')' | '/'))
        .next()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Hsla, SharedString, TestAppContext, TextRun, VisualTestContext, font, px};

    use super::keep_units;

    #[test]
    fn a_number_and_its_unit_are_held_together() {
        assert_eq!(
            keep_units("Copied 100 tables from pg to pg in 3.0 s."),
            "Copied 100 tables from pg to pg in 3.0\u{a0}s."
        );
        assert_eq!(
            keep_units("Exported 3 tables (85.2 MB), 1.2 GB/s"),
            "Exported 3 tables (85.2\u{a0}MB), 1.2\u{a0}GB/s"
        );
        assert_eq!(
            keep_units("Took 812 ms; 13 KB, 4 TB: 2 s"),
            "Took 812\u{a0}ms; 13\u{a0}KB, 4\u{a0}TB: 2\u{a0}s"
        );
    }

    #[test]
    fn other_spaces_stay() {
        for text in [
            "Copied 3 sessions",
            "Copied 3 tables in s",
            "pg 3 to mysql",
            "in s 3.0",
            "Saved to /tmp/3 MBs",
            "100 rows",
            "",
        ] {
            assert_eq!(keep_units(text), text);
        }
    }

    /// Where GPUI starts each line of `text` at `width`.
    fn lines(text: &str, width: f32, cx: &mut VisualTestContext) -> Vec<String> {
        cx.update(|window, _| {
            let run = TextRun {
                len: text.len(),
                font: font(".SystemUIFont"),
                color: Hsla::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window
                .text_system()
                .shape_text(
                    SharedString::from(text.to_owned()),
                    px(13.),
                    &[run],
                    Some(px(width)),
                    None,
                )
                .expect("shaped");
            let line = &shaped[0];
            let mut starts = vec![0];
            starts.extend(line.wrap_boundaries().iter().map(|boundary| {
                line.unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index
            }));
            starts.push(text.len());
            starts
                .windows(2)
                .map(|pair| text[pair[0]..pair[1]].to_owned())
                .collect()
        })
    }

    #[gpui_kit::test]
    fn gpui_breaks_the_line_before_the_number(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        for (text, unit) in [
            ("Copied 100 tables from pg to pg in 3.0 s.", "s."),
            ("Exported 12 tables to a folder (85.2 MB)", "MB)"),
        ] {
            let alone = |lines: &[String]| lines.iter().any(|line| line.starts_with(unit));
            let widths = (60..=420).map(|width| width as f32);
            assert!(
                widths.clone().any(|width| alone(&lines(text, width, cx))),
                "with a plain space, some width leaves {unit} alone"
            );
            let kept = keep_units(text);
            for width in widths {
                let lines = lines(&kept, width, cx);
                assert!(!alone(&lines), "{width}: {lines:?}");
            }
        }
    }
}
