//! Formatting and stdout delivery for diagnostic reports.

use std::fmt::Arguments;
use std::io::{self, ErrorKind, IsTerminal as _, Write};

use crossterm::style::{Color, Stylize as _};

use crate::config::RuntimeEnv;

/// Whether output to a stream should be colored: it is a terminal, `NO_COLOR`
/// is unset, and `TERM` is not `dumb`.
pub(crate) fn color_enabled(tty: bool, env: &RuntimeEnv) -> bool {
    tty && env.var_os("NO_COLOR").is_none() && env.var_os("TERM").is_none_or(|term| term != "dumb")
}

/// A reader that has closed stdout already has all the report it wants.
pub(crate) fn write_stdout(args: Arguments<'_>) -> io::Result<()> {
    write_report(io::stdout().lock(), args)
}

/// `print!` through [`write_stdout`], for report output that a reader may cut
/// short. Unlike `print!`, a closed stdout does not panic.
macro_rules! out {
    ($($arg:tt)*) => {
        $crate::terminal::write_stdout(format_args!($($arg)*))
    };
}

/// `println!` through [`write_stdout`]; see [`out!`].
macro_rules! outln {
    ($($arg:tt)*) => {
        $crate::terminal::write_stdout(format_args!("{}\n", format_args!($($arg)*)))
    };
}

pub(crate) use {out, outln};

fn write_report(mut output: impl Write, args: Arguments<'_>) -> io::Result<()> {
    match output.write_fmt(args).and_then(|()| output.flush()) {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

/// Writes output that is the only copy of something the server already did,
/// such as a claimed message or a newly minted token (#3292). A reader that
/// closed stdout did not get it, so unlike [`write_stdout`] this reports the
/// closed pipe as `Ok(false)` and the caller says what was not delivered.
pub(crate) fn deliver_stdout(text: &str) -> io::Result<bool> {
    deliver(io::stdout().lock(), text)
}

fn deliver(mut output: impl Write, text: &str) -> io::Result<bool> {
    match output
        .write_all(text.as_bytes())
        .and_then(|()| output.flush())
    {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) struct Terminal {
    color: bool,
    columns: usize,
    report: String,
}

impl Terminal {
    pub(crate) fn stdout(env: &RuntimeEnv) -> Self {
        Self {
            columns: crossterm::terminal::size().map_or(80, |(columns, _)| usize::from(columns)),
            ..Self::new(std::io::stdout().is_terminal(), env)
        }
    }

    fn new(tty: bool, env: &RuntimeEnv) -> Self {
        Self {
            columns: 80,
            report: String::new(),
            color: color_enabled(tty, env),
        }
    }

    pub(crate) fn header(&mut self, command: &str) {
        if self.color {
            self.report.push_str(&format!(
                "\n  {}\n  {}\n  {}\n\n",
                "◈ ai-memory".cyan().bold(),
                command,
                "────────────────────────────────────────────────".dark_grey(),
            ));
        }
    }

    pub(crate) fn section(&mut self, title: &str) {
        if self.color {
            self.report
                .push_str(&format!("\n  {}\n", title.to_uppercase().cyan().bold()));
        }
    }

    pub(crate) fn line(&mut self, args: Arguments<'_>) {
        self.text(&args.to_string());
        self.report.push('\n');
    }

    pub(crate) fn text(&mut self, text: &str) {
        self.report.push_str(&self.paint(text));
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        write_stdout(format_args!("{}", self.report))
    }

    /// Plain reports remain exact; interactive reports add margins and wrap prose.
    fn paint(&self, text: &str) -> String {
        if !self.color {
            return text.to_owned();
        }
        text.split_inclusive('\n')
            .map(|line| {
                let value = line.trim_end_matches('\n');
                let trimmed = value.trim_start();
                let value = self.layout(value);
                let color = if trimmed.starts_with(['⚠', '!', '?']) {
                    Some(Color::Yellow)
                } else if trimmed.starts_with('✓') {
                    Some(Color::Green)
                } else if ["pages:", "sessions:", "observations:"]
                    .iter()
                    .any(|key| trimmed.starts_with(key))
                {
                    Some(Color::Cyan)
                } else {
                    None
                };
                let decorated = if let Some(color) = color {
                    value.with(color).bold().to_string()
                } else if value.starts_with(' ')
                    && let Some((label, rest)) = value.split_once(':')
                    && label.trim().len() <= 22
                {
                    format!("{}:{rest}", label.dark_grey())
                } else {
                    value
                };
                format!(
                    "{decorated}{}",
                    if line.ends_with('\n') { "\n" } else { "" }
                )
            })
            .collect()
    }

    fn layout(&self, line: &str) -> String {
        if line.is_empty() {
            return String::new();
        }
        let text = line.trim_start();
        let indent = " ".repeat((line.len() - text.len()).max(2));
        let mut result = String::new();
        let mut rest = text;
        // Byte lengths are conservative for Unicode terminal columns. Keep long
        // tokens intact, and only wrap at spaces: paths and words are never cut.
        let available = self.columns.saturating_sub(indent.len() + 1).max(1);
        while rest.len() > available {
            let split = rest
                .char_indices()
                .take_while(|(index, _)| *index <= available)
                .filter(|(_, ch)| *ch == ' ')
                .map(|(index, _)| index)
                .last();
            let Some(split) = split.filter(|index| *index > 0) else {
                break;
            };
            result.push_str(&indent);
            result.push_str(&rest[..split]);
            result.push('\n');
            rest = &rest[split + 1..];
        }
        result.push_str(&indent);
        result.push_str(rest);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_write_ignores_broken_pipe_and_propagates_other_errors() {
        struct FailingWriter(ErrorKind);

        impl Write for FailingWriter {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(self.0.into())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        assert!(write_report(FailingWriter(ErrorKind::BrokenPipe), format_args!("report")).is_ok());
        let error = write_report(
            FailingWriter(ErrorKind::PermissionDenied),
            format_args!("report"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);

        assert!(!deliver(FailingWriter(ErrorKind::BrokenPipe), "body").unwrap());
        let error = deliver(FailingWriter(ErrorKind::PermissionDenied), "body").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        let mut delivered = Vec::new();
        assert!(deliver(&mut delivered, "body").unwrap());
        assert_eq!(delivered, b"body");
    }

    #[test]
    fn redirects_no_color_and_dumb_terminals_keep_exact_report_text() {
        let text = "  pages: 12\n⚠ Review hooks\n    ai-memory install-hooks --agent codex --apply\n  db: C:\\memory dir\\db.sqlite\n";
        for (tty, pairs) in [
            (false, vec![]),
            (true, vec![("NO_COLOR", "")]),
            (true, vec![("NO_COLOR", "1")]),
            (true, vec![("TERM", "dumb")]),
        ] {
            let terminal = Terminal::new(tty, &RuntimeEnv::with_process_env_for_tests(&pairs));
            assert!(!terminal.color);
            assert_eq!(terminal.paint(text), text);
        }
    }

    #[test]
    fn interactive_margins_and_wrapping_keep_words_and_nested_indentation() {
        let terminal = Terminal {
            color: true,
            columns: 48,
            report: String::new(),
        };
        for text in [
            "ai-memory 3.0.0 (server)",
            "Capture coverage for preview/onboarding (server http://127.0.0.1:49374)",
            "⚠ Codex skips its untrusted hooks. Open Codex, run /hooks, and trust them.",
            "      └ nested remedy",
            "        ai-memory install-hooks --agent claude-code --apply",
        ] {
            let rendered = terminal.layout(text);
            assert_eq!(
                rendered.split_whitespace().collect::<Vec<_>>(),
                text.split_whitespace().collect::<Vec<_>>()
            );
            assert!(
                rendered
                    .lines()
                    .all(|line| line.starts_with("  ") && line.len() <= 48)
            );
            if text.starts_with("      ") {
                assert!(rendered.lines().all(|line| line.starts_with("      ")));
            }
        }
        assert_eq!(terminal.layout(""), "");
        assert_eq!(terminal.layout("  "), "  ");
    }

    #[test]
    fn styled_reports_preserve_words_including_unknown_fields() {
        let terminal = Terminal::new(
            true,
            &RuntimeEnv::with_process_env_for_tests(&[("TERM", "xterm-256color")]),
        );
        let text = "  pages: 42\n  future field: /a/path with spaces\n✓ Agent captured\n⚠ Unknown warning; keep this remedy\n? Capture unknown\n";
        let decorated = terminal.paint(text);
        assert!(decorated.contains('\u{1b}'));
        let mut plain = String::new();
        let mut chars = decorated.chars();
        while let Some(ch) = chars.next() {
            if ch == '\u{1b}' {
                for code in chars.by_ref() {
                    if code == 'm' {
                        break;
                    }
                }
            } else {
                plain.push(ch);
            }
        }
        assert_eq!(
            plain.split_whitespace().collect::<Vec<_>>(),
            text.split_whitespace().collect::<Vec<_>>()
        );
        assert!(plain.lines().all(|line| line.starts_with("  ")));
    }
}
