//! Which XLSX cells hold dates, and what those dates are.
//!
//! A date cell stores a number of days. Only the number format of the cell's
//! style tells it from a plain number.

use std::collections::HashMap;

use anyhow::{Context, Result};
use quick_xml::Reader as XmlReader;
use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};

const DAY_SECONDS: i64 = 86_400;
const DAY_MILLIS: i64 = DAY_SECONDS * 1_000;
/// Days from the 1900 date system to the 1904 one, an option from old Macs.
const DATE_1904_OFFSET: i64 = 1_462;
/// Days from 0000-03-01, where [`iso_date`] starts counting, to XLSX day 0.
const CIVIL_OFFSET: i64 = 693_899;
/// 1900-03-01. Applications disagree about earlier days, because day 60 stands
/// for 1900-02-29, which never existed.
const FIRST_DAY: i64 = 61;
/// 9999-12-31, the last day a sheet can show.
const LAST_DAY: i64 = 2_958_465;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DateFormat {
    Date,
    Time,
    DateTime,
    /// Hours that count past 24, such as `[h]:mm`.
    Duration,
}

/// The date formats of a workbook, by cell style index.
#[derive(Debug)]
pub(crate) struct XlsxDates {
    styles: Vec<Option<DateFormat>>,
    date_1904: bool,
}

impl XlsxDates {
    #[cfg(test)]
    pub(crate) const NONE: Self = Self {
        styles: Vec::new(),
        date_1904: false,
    };

    /// Dates are a refinement of the numbers a sheet stores, so metadata that
    /// does not parse leaves those numbers instead of failing the import.
    pub(crate) fn parse(workbook: &str, styles: Option<&str>) -> Self {
        Self {
            styles: styles
                .and_then(|xml| cell_styles(xml).ok())
                .unwrap_or_default(),
            date_1904: uses_1904_dates(workbook).unwrap_or(false),
        }
    }

    /// The date in a number cell, in ISO order whatever the locale of the
    /// sheet. `None` when the cell is a plain number.
    pub(crate) fn text(&self, style: Option<usize>, raw: &str) -> Option<String> {
        let format = (*self.styles.get(style?)?)?;
        let serial = raw.trim().parse::<f64>().ok()?;
        if !(0.0..(LAST_DAY + 1) as f64).contains(&serial) {
            return None;
        }
        let seconds = (serial * DAY_SECONDS as f64).round() as i64;
        // A hidden time just before midnight must not round a date-only
        // cell into tomorrow. A displayed time can still roll over to 00:00.
        // Rounding to the millisecond first keeps floating-point residue,
        // such as a formula's 46387.999999999993 for 46388, on its own day.
        let day = if format == DateFormat::Date {
            (serial * DAY_MILLIS as f64).round() as i64 / DAY_MILLIS
        } else {
            seconds / DAY_SECONDS
        };
        let day = day + if self.date_1904 { DATE_1904_OFFSET } else { 0 };
        let time = clock(seconds % DAY_SECONDS);
        match format {
            DateFormat::Time => Some(time),
            DateFormat::Duration => Some(clock(seconds)),
            _ if !(FIRST_DAY..=LAST_DAY).contains(&day) => None,
            DateFormat::Date => Some(iso_date(day)),
            DateFormat::DateTime => Some(format!("{} {time}", iso_date(day))),
        }
    }
}

fn clock(seconds: i64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// Gregorian date of a day count, by Howard Hinnant's `civil_from_days`:
/// <https://howardhinnant.github.io/date_algorithms.html#civil_from_days>
fn iso_date(day: i64) -> String {
    let days = day + CIVIL_OFFSET;
    let (era, day_of_era) = (days / 146_097, days % 146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = (shifted_month + 2) % 12 + 1;
    let year = era * 400 + year_of_era + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn attribute(tag: &BytesStart<'_>, name: &str) -> Result<Option<String>> {
    Ok(match tag.try_get_attribute(name)? {
        Some(value) => Some(
            value
                .normalized_value(XmlVersion::Implicit1_0)?
                .into_owned(),
        ),
        None => None,
    })
}

fn uses_1904_dates(workbook: &str) -> Result<bool> {
    let mut reader = XmlReader::from_str(workbook);
    loop {
        match reader
            .read_event()
            .context("parse XLSX workbook metadata")?
        {
            Event::Start(tag) | Event::Empty(tag) if tag.local_name().as_ref() == "workbookPr" => {
                let value = attribute(&tag, "date1904")?;
                return Ok(matches!(value.as_deref(), Some("1" | "true")));
            }
            Event::Eof => return Ok(false),
            _ => {}
        }
    }
}

fn cell_styles(xml: &str) -> Result<Vec<Option<DateFormat>>> {
    let mut reader = XmlReader::from_str(xml);
    let mut custom = HashMap::new();
    let mut styles = Vec::new();
    // `xf` also appears under `cellStyleXfs`, which cells do not index.
    let mut in_cell_styles = false;
    loop {
        match reader.read_event().context("parse XLSX styles")? {
            Event::Start(tag) if tag.local_name().as_ref() == "cellXfs" => in_cell_styles = true,
            Event::End(tag) if tag.local_name().as_ref() == "cellXfs" => return Ok(styles),
            Event::Start(tag) | Event::Empty(tag) => match tag.local_name().as_ref() {
                "numFmt" => {
                    if let Some(id) = attribute(&tag, "numFmtId")?
                        && let Some(code) = attribute(&tag, "formatCode")?
                    {
                        custom.insert(id, date_format(&code));
                    }
                }
                "xf" if in_cell_styles => {
                    let id = attribute(&tag, "numFmtId")?.unwrap_or_default();
                    styles.push(match custom.get(&id) {
                        Some(format) => *format,
                        None => built_in_date_format(&id),
                    });
                }
                _ => {}
            },
            Event::Eof => return Ok(styles),
            _ => {}
        }
    }
}

/// Formats a workbook names by number only, without their code. 27 and up are
/// the East Asian ones that mean the same in every such locale.
/// <https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.spreadsheet.numberingformat>
fn built_in_date_format(id: &str) -> Option<DateFormat> {
    match id.parse::<u32>().ok()? {
        14..=17 | 27..=31 | 36 | 50..=54 | 57 | 58 => Some(DateFormat::Date),
        18..=21 | 32 | 33 | 45 | 47 => Some(DateFormat::Time),
        22 => Some(DateFormat::DateTime),
        46 => Some(DateFormat::Duration),
        _ => None,
    }
}

/// Classify a format code by its first section, the one for positive numbers.
/// Quoted, escaped and bracketed text is not a date part: `0.00 "days"` and
/// `[Red]0` are numbers.
fn date_format(code: &str) -> Option<DateFormat> {
    let mut chars = code.chars().map(|ch| ch.to_ascii_lowercase()).peekable();
    let (mut date, mut time) = (false, false);
    let (mut after_hour, mut pending_month) = (false, false);
    while let Some(ch) = chars.next() {
        match ch {
            ';' => break,
            '"' => {
                chars.by_ref().find(|ch| *ch == '"');
                continue;
            }
            '\\' | '_' | '*' => {
                chars.next();
                continue;
            }
            '[' => {
                let inner: String = chars.by_ref().take_while(|ch| *ch != ']').collect();
                let is_unit = |ch: char| matches!(ch, 'h' | 'm' | 's');
                if !inner.is_empty() && inner.chars().all(is_unit) {
                    return Some(DateFormat::Duration);
                }
                continue;
            }
            'y' | 'd' => date = true,
            'h' | 's' => time = true,
            // Consume the time markers as units so AM/PM contributes no month.
            'a' if chars.clone().take(4).eq("m/pm".chars()) => {
                chars.nth(3);
                time = true;
            }
            'a' if chars.clone().take(2).eq("/p".chars()) => {
                chars.nth(1);
                time = true;
            }
            'm' => {
                let mut width = 1;
                while chars.next_if_eq(&'m').is_some() {
                    width += 1;
                }
                date |= width >= 3;
            }
            _ => continue,
        }
        // Only m and mm can mean minutes, after hours or before seconds.
        // Separators and literals do not count as intervening fields.
        // https://support.microsoft.com/en-gb/excel/review-guidelines-for-customizing-a-number-format
        date |= pending_month && ch != 's';
        pending_month = ch == 'm' && !after_hour;
        after_hour = ch == 'h';
    }
    match (date || pending_month, time) {
        (true, true) => Some(DateFormat::DateTime),
        (true, false) => Some(DateFormat::Date),
        (false, true) => Some(DateFormat::Time),
        (false, false) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dates(codes: &[&str], date_1904: bool) -> XlsxDates {
        XlsxDates {
            styles: codes.iter().map(|code| date_format(code)).collect(),
            date_1904,
        }
    }

    #[test]
    fn format_codes_tell_dates_from_numbers() {
        for (code, expected) in [
            ("yyyy\\-mm\\-dd", Some(DateFormat::Date)),
            ("[$-409]d\\-mmm\\-yy;@", Some(DateFormat::Date)),
            ("mmmm", Some(DateFormat::Date)),
            ("yyyy\"年\"m\"月\"d\"日\"", Some(DateFormat::Date)),
            ("dd/mm/yyyy hh:mm", Some(DateFormat::DateTime)),
            ("[$-F400]h:mm:ss\\ AM/PM", Some(DateFormat::Time)),
            ("mm:ss.0", Some(DateFormat::Time)),
            ("h:mm am/pm", Some(DateFormat::Time)),
            ("h:mm A/P", Some(DateFormat::Time)),
            ("AM/PM", Some(DateFormat::Time)),
            ("a/p", Some(DateFormat::Time)),
            ("h:mm \"mmm\"", Some(DateFormat::Time)),
            ("hh\\:mm \\m", Some(DateFormat::Time)),
            ("mm \"min\" ss", Some(DateFormat::Time)),
            ("hh:mm;mmm", Some(DateFormat::Time)),
            ("[h]:mm", Some(DateFormat::Duration)),
            ("[mm]:ss", Some(DateFormat::Duration)),
            ("General", None),
            ("0.00E+00", None),
            ("#,##0.00 \"days\"", None),
            ("#,##0\\ \\d", None),
            ("[Red]#,##0;[Red]\\-#,##0", None),
            ("_-* #,##0.00\\ [$USD]_-", None),
            ("0;\"dd/mm\"", None),
            ("0;yyyy", None),
            ("@", None),
        ] {
            assert_eq!(date_format(code), expected, "{code}");
        }
    }

    #[test]
    fn month_and_time_formats_keep_different_months_distinct() {
        for code in [
            "mmmm hh:mm",
            "MMM h:mm AM/PM",
            "mm hh:mm",
            "m h:mm A/P",
            "hh:mm:ss m",
            "hh:mm mmm",
            "hh \"in\" mmmm",
            "mmmmm hh:mm",
        ] {
            let dates = dates(&[code], false);
            for (serial, expected) in [
                ("46065.60416666666", "2026-02-12 14:30:00"),
                ("46093.60416666666", "2026-03-12 14:30:00"),
            ] {
                assert_eq!(
                    dates.text(Some(0), serial).as_deref(),
                    Some(expected),
                    "{code}"
                );
            }
        }
    }

    #[test]
    fn serial_days_become_iso_dates() {
        let dates = dates(
            &["yyyy-mm-dd", "yyyy-mm-dd hh:mm", "hh:mm", "[h]:mm"],
            false,
        );
        for (style, raw, expected) in [
            (0, "61", Some("1900-03-01")),
            (0, "36585", Some("2000-02-29")),
            (0, "46381", Some("2026-12-25")),
            (0, "46387", Some("2026-12-31")),
            // The subsecond time is hidden by a date-only format.
            (0, "46387.99999768518", Some("2026-12-31")),
            // Floating-point residue below midnight is still that midnight.
            (0, "46387.999999999993", Some("2027-01-01")),
            (0, "60.999999999993", Some("1900-03-01")),
            (1, "46387.99999768518", Some("2027-01-01 00:00:00")),
            (0, "46388", Some("2027-01-01")),
            (0, "2958465", Some("9999-12-31")),
            (1, "46384.604166666664", Some("2026-12-28 14:30:00")),
            // Rounding to the next second can reach midnight.
            (1, "46384.999999999", Some("2026-12-29 00:00:00")),
            (2, "0.385416666666667", Some("09:15:00")),
            (3, "1.10416666666667", Some("26:30:00")),
            // Not a day a sheet can show the same way everywhere, or at all.
            (0, "60", None),
            (0, "60.99999768518", None),
            (0, "-1", None),
            (0, "2958466", None),
            (0, "NaN", None),
            (0, "soon", None),
            (4, "46381", None),
        ] {
            assert_eq!(dates.text(Some(style), raw).as_deref(), expected, "{raw}");
        }
        assert_eq!(dates.text(None, "46381"), None);
    }

    #[test]
    fn the_1904_date_system_moves_dates_but_not_times() {
        let dates = dates(&["yyyy-mm-dd", "hh:mm"], true);
        assert_eq!(dates.text(Some(0), "44919").as_deref(), Some("2026-12-25"));
        assert_eq!(dates.text(Some(0), "0").as_deref(), Some("1904-01-01"));
        assert_eq!(
            dates.text(Some(0), "44925.99999768518").as_deref(),
            Some("2026-12-31")
        );
        assert_eq!(dates.text(Some(0), "2958465"), None);
        assert_eq!(dates.text(Some(1), "0.5").as_deref(), Some("12:00:00"));
        for (workbook, expected) in [
            (r#"<workbook><workbookPr date1904="1"/></workbook>"#, true),
            (
                r#"<workbook><workbookPr date1904="true"/></workbook>"#,
                true,
            ),
            (r#"<workbook><workbookPr date1904="0"/></workbook>"#, false),
            (r#"<workbook><workbookPr/></workbook>"#, false),
            (r#"<workbook/>"#, false),
        ] {
            let dates = XlsxDates::parse(workbook, None);
            assert_eq!(dates.date_1904, expected, "{workbook}");
        }
    }
}
