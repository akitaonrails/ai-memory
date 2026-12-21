//! Static diagrams for wiki pages. Only the image bytes cross into the page,
//! never SVG markup, renderer diagnostics or user-provided HTML.
use ai_memory_core::i18n::Localizer;
use askama::Template;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use mermaid_rs_renderer::{RenderOptions, compute_layout, parse_mermaid_strict, render_svg};
use pulldown_cmark::{CodeBlockKind, Event, Tag, TagEnd, html};

const MAX_DIAGRAMS: usize = 8;
const MAX_SOURCE: usize = 8192;
const MAX_SVG: usize = 256 * 1024;

#[derive(Template)]
#[template(path = "_mermaid.html")]
struct Diagram<'a> {
    i18n: &'a Localizer,
    image: Image,
    source: &'a str,
}

/// Wrap only recognized fences after Markdown sanitization. Let pulldown
/// render the original block on any failure, including a renderer panic.
pub(super) fn diagrams<'a>(
    mut events: impl Iterator<Item = Event<'a>>,
    i18n: &Localizer,
) -> impl Iterator<Item = Event<'a>> {
    let mut remaining = MAX_DIAGRAMS;
    std::iter::from_fn(move || {
        let start = events.next()?;
        if remaining == 0
            || !matches!(&start, Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info)))
            if info.split_whitespace().next() == Some("mermaid"))
        {
            return Some(start);
        }
        remaining -= 1;
        let mut source = String::new();
        for event in events.by_ref() {
            match event {
                Event::Text(text) => source.push_str(&text),
                Event::End(TagEnd::CodeBlock) => break,
                _ => {}
            }
        }
        let block = std::panic::catch_unwind(|| image(&source))
            .ok()
            .flatten()
            .and_then(|image| {
                Diagram {
                    i18n,
                    image,
                    source: &source,
                }
                .render()
                .ok()
            })
            .unwrap_or_else(|| {
                let mut code = String::new();
                html::push_html(
                    &mut code,
                    [
                        start,
                        Event::Text(source.into()),
                        Event::End(TagEnd::CodeBlock),
                    ]
                    .into_iter(),
                );
                code
            });
        Some(Event::Html(block.into()))
    })
}

struct Image {
    data: String,
    wide: bool,
}

fn image(source: &str) -> Option<Image> {
    // Limit parser input before expansion and graph size before layout.
    // The renderer's fast text metrics cover ASCII only: any other character
    // makes it scan the system fonts and copy one into `$XDG_CACHE_HOME/mmdr`
    // (or `~/.cache/mmdr`), a filesystem write on a page read. Non-ASCII
    // diagrams stay code until the renderer can measure them without that.
    if !source.is_ascii()
        || source.len() > MAX_SOURCE
        || source.lines().count() > 128
        || source.contains("%%{")
        || source.matches('&').count() > 32
        || source.lines().any(|line| line.trim_end().ends_with("-->"))
    {
        return None;
    }
    let kind = source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("%%"))?
        .split_whitespace()
        .next()?
        .trim_end_matches(';');
    // Entity-relationship diagrams are left out: their renderer measures
    // attribute text with real font metrics whatever `fast_text_metrics`
    // says, which scans the system fonts and copies them into
    // `$XDG_CACHE_HOME/mmdr` (or `~/.cache/mmdr`) on a page read.
    if !matches!(
        kind,
        "graph"
            | "flowchart"
            | "sequenceDiagram"
            | "classDiagram"
            | "stateDiagram"
            | "stateDiagram-v2"
    ) {
        return None;
    }
    let graph = parse_mermaid_strict(source).ok()?.graph;
    if graph.nodes.len() > 64
        || graph.edges.len() > 96
        || graph.subgraphs.len() > 12
        // Custom style values are arbitrary strings interpolated into SVG
        // attributes. Keep them out of even a separately saved image.
        || !graph.class_defs.is_empty()
        || !graph.node_styles.is_empty()
        || !graph.subgraph_styles.is_empty()
        || !graph.edge_styles.is_empty()
        || graph.edge_style_default.is_some()
        || !graph.node_links.is_empty()
        || (graph.nodes.is_empty() && graph.sequence_participants.is_empty())
    {
        return None;
    }
    // Avoid scanning system fonts and writing a font cache on page reads.
    let mut options = RenderOptions::default();
    options.layout.fast_text_metrics = true;
    let layout = compute_layout(&graph, &options.theme, &options.layout);
    if matches!(
        layout.diagram,
        mermaid_rs_renderer::layout::DiagramData::Error(_)
    ) {
        return None;
    }
    let size = mermaid_rs_renderer::measure_svg_dimensions(&layout, &options.layout, None);
    if !(0.0..=8192.0).contains(&size.width) || !(0.0..=8192.0).contains(&size.height) {
        return None;
    }
    let svg = render_svg(&layout, &options.theme, &options.layout);
    (svg.len() <= MAX_SVG).then(|| Image {
        data: STANDARD.encode(svg),
        wide: size.width > 600.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_memory_core::i18n::Language;
    use pulldown_cmark::Parser;

    #[test]
    fn supported_diagrams_render() {
        for source in [
            "graph TD\n    A --> B",
            "flowchart LR\n    A[Start] --> B[End]",
            "sequenceDiagram\n    A->>B: Hello",
            "classDiagram\n    Page --> Project",
            "stateDiagram-v2\n    [*] --> Ready",
        ] {
            assert!(image(source).is_some(), "{source}");
        }
    }

    #[test]
    fn unsupported_invalid_and_expensive_inputs_stay_as_code() {
        for source in [
            "flowchart LR\nA -->",
            "flowchart TD\nsubgraph unclosed\nA --> B",
            "not a diagram",
            "flowchart LR\n    A[Início] --> B[Fim]",
            "erDiagram\n    PROJECT ||--o{ PAGE : contains",
            "graph TD\nA --> B\nstyle A fill:url(https://example.invalid)",
            "graph TD\nA --> B\nclick A \"https://example.invalid\"",
            "%%{init: {}}%%\nflowchart LR\nA --> B",
            &format!("graph TD\nA[{}] --> B", "x".repeat(MAX_SOURCE)),
            &format!(
                "graph TD\n{}",
                (0..70).map(|i| format!("A --> n{i}\n")).collect::<String>()
            ),
        ] {
            assert!(image(source).is_none());
        }
        let source = "~~~mermaid\nflowchart LR\nA --> B\n~~~\n".repeat(MAX_DIAGRAMS + 1);
        let mut out = String::new();
        let locale = Localizer::new(Language::English);
        html::push_html(&mut out, diagrams(Parser::new(&source), &locale));
        assert_eq!(out.matches("<figure").count(), MAX_DIAGRAMS);
        assert_eq!(out.matches("language-mermaid").count(), MAX_DIAGRAMS + 1);
        assert!(out.ends_with("</code></pre>\n"));
    }

    /// A page read must not touch the filesystem. The renderer keeps a font
    /// cache under `$XDG_CACHE_HOME/mmdr` (else `$HOME/.cache/mmdr`), written
    /// whenever it falls back to real font metrics. The child process points
    /// both at an empty directory and renders every supported kind, with the
    /// labels and members that reach text measurement, plus the two inputs
    /// that write it: a non-ASCII label and an entity-relationship diagram
    /// with attributes.
    #[test]
    fn rendering_writes_no_font_cache() {
        const CHILD_MARKER: &str = "AI_MEMORY_TEST_MERMAID_FONT_CACHE_CHILD";
        if std::env::var_os(CHILD_MARKER).is_some() {
            let fences = [
                "flowchart LR\n    A[Start] -->|label| B{Choice}\n    B --> C((Done))",
                "graph TD\n    subgraph one\n    A --> B\n    end",
                "sequenceDiagram\n    A->>B: Hello there\n    B->>A: Reply",
                "classDiagram\n    class Page {\n        +String title\n        +render() bool\n    }\n    Page --> Project",
                "stateDiagram-v2\n    [*] --> Ready\n    Ready --> Done : finish",
                "flowchart LR\n    A[Início] --> B[Olá]",
                "erDiagram\n    PROJECT {\n        string name PK\n        int id FK\n    }\n    PROJECT ||--o{ PAGE : contains",
            ];
            let body: String = fences
                .iter()
                .map(|fence| format!("```mermaid\n{fence}\n```\n\n"))
                .collect();
            let mut out = String::new();
            let locale = Localizer::new(Language::English);
            html::push_html(&mut out, diagrams(Parser::new(&body), &locale));
            // Every supported kind above must reach the renderer.
            assert!(out.matches("<figure").count() >= fences.len() - 2, "{out}");
            println!("mermaid-font-cache-child-rendered");
            return;
        }

        let cache = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("markdown::mermaid::tests::rendering_writes_no_font_cache")
            .arg("--test-threads=1")
            .arg("--nocapture")
            .env(CHILD_MARKER, "1")
            .env("XDG_CACHE_HOME", cache.path())
            .env("HOME", cache.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("mermaid-font-cache-child-rendered"),
            "child test failed:\nstdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let written: Vec<_> = std::fs::read_dir(cache.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert!(written.is_empty(), "rendering wrote {written:?}");
    }
}
