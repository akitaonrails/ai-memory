//! Insert only missing Hermes settings. Re-serializing config.yaml would lose
//! comments and could change how Hermes reads unrelated YAML scalars.

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::render_shared::HERMES_LIFECYCLE_EVENTS;

const MANUAL: &str = "cannot merge this Hermes config.yaml without changing existing settings. Run without --apply and merge the preview manually";

/// The commands `install-hooks --agent hermes` renders: the binary's `hook`
/// subcommand with `--agent hermes`, wherever the binary lives.
pub(super) fn is_ai_memory_hermes_hook(command: &str) -> bool {
    let argv: Vec<&str> = command.split_whitespace().collect();
    argv.contains(&"hook") && argv.windows(2).any(|pair| pair == ["--agent", "hermes"])
}

fn is_native_hook(entry: &Value) -> bool {
    entry
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(is_ai_memory_hermes_hook)
}

fn parse(text: &str) -> Result<Value> {
    if text
        .lines()
        .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
    {
        return Ok(json!({}));
    }
    // A parser diagnostic can quote arbitrary lines from the user's config.
    serde_saphyr::from_str(text).map_err(|_| anyhow::anyhow!(MANUAL))
}

/// The input block is the installer's own preview, without its help text.
/// Compute the intended change independently of the splice, and require the
/// resulting document to parse to exactly that value before any write.
pub(super) fn merge(original: &str, section: &str, block: &str) -> Result<String> {
    let mut expected = parse(original)?;
    let root = expected.as_object_mut().context(MANUAL)?;
    let incoming = parse(block)?;
    let entries = incoming[section].as_object().context(MANUAL)?;
    let mut lines: Vec<String> = original.lines().map(str::to_owned).collect();
    if let Some(current) = root.get_mut(section) {
        let current = current.as_object_mut().context(MANUAL)?;
        if section == "hooks" {
            // The community plugin handles the lifecycle. If it appeared
            // since the last install, never silently keep double capture.
            for (event, _) in HERMES_LIFECYCLE_EVENTS {
                if !entries.contains_key(event)
                    && current
                        .get(event)
                        .and_then(Value::as_array)
                        .is_some_and(|hooks| hooks.iter().any(is_native_hook))
                {
                    anyhow::bail!(
                        "Hermes plugin detected. Review the existing ai-memory {event} hook before applying the tool hooks"
                    );
                }
            }
        }
        let mut missing = Vec::new();
        let mut generated = block.lines().skip(1).peekable();
        while let Some(key_line) = generated.next() {
            let mut member = vec![key_line];
            while let Some(line) = generated.next_if(|l| l.starts_with("    ")) {
                member.push(line);
            }
            // The MCP snippet has one user-named, quoted key. Hook event
            // names are fixed, unquoted identifiers.
            let key = if section == "hooks" {
                key_line.trim().strip_suffix(':').context(MANUAL)?
            } else {
                entries.keys().next().context(MANUAL)?
            };
            let entry = entries.get(key).context(MANUAL)?;
            match current.get_mut(key) {
                None => {
                    current.insert(key.into(), entry.clone());
                    missing.extend(member);
                }
                Some(existing) if existing == entry => {}
                Some(existing) if section == "hooks" => {
                    let hooks = existing.as_array_mut().context(MANUAL)?;
                    let hook = &entry[0];
                    if hooks.contains(hook) {
                        continue;
                    }
                    ensure!(!hooks.iter().any(is_native_hook), "{MANUAL}");
                    hooks.push(hook.clone());
                    insert(&mut lines, section, Some(key), &member[1..])?;
                }
                Some(_) => anyhow::bail!(MANUAL),
            }
        }
        if !missing.is_empty() {
            insert(&mut lines, section, None, &missing)?;
        }
    } else {
        if original.trim() == "{}" {
            lines.clear();
        }
        lines.extend(block.lines().map(str::to_owned));
        root.insert(section.into(), incoming[section].clone());
    }
    if lines.iter().map(String::as_str).eq(original.lines()) {
        return Ok(original.to_owned());
    }
    let newline = if original.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut result = lines.join(newline);
    result.push_str(newline);
    ensure!(parse(&result)? == expected, "{MANUAL}");
    Ok(result)
}

/// Ordinary block mappings, including PyYAML's indentless sequences.
/// Leave a nonempty flow collection or ambiguous layout for manual editing.
fn insert(
    lines: &mut Vec<String>,
    section: &str,
    event: Option<&str>,
    fragment: &[&str],
) -> Result<()> {
    let heading = format!("{section}:");
    let mut header = lines
        .iter()
        .position(|line| line.starts_with(&heading))
        .context(MANUAL)?;
    let content = |s: &str| !s.trim().is_empty() && !s.trim_start().starts_with('#');
    if let Some(event) = event {
        let heading = format!("{event}:");
        header = lines
            .iter()
            .enumerate()
            .skip(header + 1)
            .take_while(|(_, l)| !content(l) || l.starts_with(' '))
            .find(|(_, l)| l.trim_start().starts_with(&heading))
            .map(|(i, _)| i)
            .context(MANUAL)?;
    }
    let line = &mut lines[header];
    let indent = line.len() - line.trim_start().len();
    let (_, tail) = line.split_once(':').context(MANUAL)?;
    let value = tail.split('#').next().unwrap_or_default().trim();
    let empty = if event.is_some() { "[]" } else { "{}" };
    if value == empty {
        *line = line.replacen(empty, "", 1).trim_end().to_owned();
    } else {
        ensure!(value.is_empty(), "{MANUAL}");
    }
    let mut children = lines
        .iter()
        .enumerate()
        .skip(header + 1)
        .filter(|(_, l)| content(l))
        .peekable();
    let mut width = indent + 2;
    if let Some((_, first)) = children.peek() {
        let spaces = first.len() - first.trim_start().len();
        if spaces > indent || (spaces == indent && first.trim_start().starts_with('-')) {
            width = spaces;
        }
    }
    // Keep the operator's commands first, including siblings whose dash
    // lines up with the event key.
    let (at, base) = if event.is_some() {
        let end = children.find(|(_, l)| {
            let text = l.trim_start();
            let spaces = l.len() - text.len();
            spaces < indent || (spaces == indent && !text.starts_with('-'))
        });
        (end.map_or(lines.len(), |(i, _)| i), 4)
    } else {
        (header + 1, 2)
    };
    let prefix = " ".repeat(width);
    for (offset, line) in fragment.iter().enumerate() {
        lines.insert(
            at + offset,
            format!("{prefix}{}", line.get(base..).context(MANUAL)?),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: &str = "hooks:\n  pre_tool_call:\n    - command: example\n";

    #[test]
    fn expands_empty_collections_and_preserves_crlf_and_comments() {
        for input in [
            "hooks: {} # mine\r\n",
            "hooks:\r\n    pre_tool_call: [] # mine\r\n",
        ] {
            let merged = merge(input, "hooks", BLOCK).unwrap();
            assert_eq!(parse(&merged).unwrap(), parse(BLOCK).unwrap());
            assert!(merged.contains("# mine\r\n"));
            assert!(!merged.replace("\r\n", "").contains('\n'));
            assert_eq!(merge(&merged, "hooks", BLOCK).unwrap(), merged);
        }
    }

    #[test]
    fn does_not_duplicate_a_native_command_without_a_server_url() {
        let existing = "hooks:\n  pre_tool_call:\n    - command: ai-memory hook --event pre-tool-use --agent hermes\n";
        assert!(merge(existing, "hooks", BLOCK).is_err());
    }

    #[test]
    fn refuses_ambiguous_layouts_without_echoing_config_values() {
        for input in [
            "hooks: [private",
            "hooks: private\n",
            "hooks: {other: [private]}\n",
            "hooks:\n  pre_tool_call: private\n",
            "hooks:\n  other: private\nhooks: {}\n",
        ] {
            let error = merge(input, "hooks", BLOCK).unwrap_err();
            assert_eq!(error.to_string(), MANUAL);
        }
    }
}
