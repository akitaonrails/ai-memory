//! Bounded, dry-run-first extraction of one local document into one wiki page.
//!
//! The extractor accepts only an explicit file. It has no watch mode, never
//! follows a final-component symlink, never stores an absolute source path in
//! the page, and writes through the conditional public MCP tool.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
#[cfg(unix)]
use std::fs::OpenOptions;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use ai_memory_client::sanitize_external_text;
use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use quick_xml::Reader as XmlReader;
use quick_xml::events::Event;
use quick_xml::name::{QName, ResolveResult};
use quick_xml::reader::NsReader;
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zip::ZipArchive;

use crate::ImportClient;
use crate::agentmemory::{validate_dest_prefix, validate_planned_path};
use crate::mcp::{McpWrite, Precondition, PreconditionFailed};
use crate::xlsx_dates::XlsxDates;

const IMPORT_VERSION: &str = "document-v1";
const DEFAULT_DEST_PREFIX: &str = "imported/documents";
const MAX_SOURCE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 4_096;
const MAX_ARCHIVE_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ARCHIVE_EXPANDED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: usize = 1024 * 1024;
const MAX_WORKING_TEXT_BYTES: usize = 2 * MAX_EXTRACTED_BYTES;
const MAX_PDF_PAGES: usize = 2_000;
const MAX_PDF_STREAM_BYTES: usize = 16 * 1024 * 1024;
const MAX_SHEETS: usize = 64;
const MAX_SPREADSHEET_CELLS: usize = 100_000;
const MAX_SHARED_STRINGS: usize = MAX_SPREADSHEET_CELLS;
/// Keep omitted columns in a spreadsheet or merged Word cell up to this gap.
/// A wider jump, such as A to XFD, keeps one separator: expanding it would
/// materialize the empty rectangle and blow the extraction budget.
const MAX_OFFICE_OMITTED_COLUMNS: u32 = 32;

/// Extract one supported local document into one attributed wiki page.
#[derive(Parser, Debug, Clone)]
pub(crate) struct DocumentArgs {
    /// Local PDF, DOCX, PPTX, XLSX, text, Markdown, VTT, or SRT file.
    #[arg(long)]
    file: PathBuf,
    /// Explicit destination workspace. Required with --apply.
    #[arg(long)]
    workspace: Option<String>,
    /// Explicit destination project. Required with --apply.
    #[arg(long)]
    project: Option<String>,
    /// Destination family for imported pages.
    #[arg(long, default_value = DEFAULT_DEST_PREFIX)]
    dest_prefix: String,
    /// Override the page title. The destination path still derives from the file.
    #[arg(long)]
    title: Option<String>,
    #[arg(
        long,
        env = "AI_MEMORY_SERVER_URL",
        default_value = crate::DEFAULT_SERVER_URL
    )]
    server_url: String,
    #[command(flatten)]
    auth: crate::AuthArgs,
    /// Perform the conditional MCP write. Without this flag, only print a plan.
    #[arg(long)]
    apply: bool,
    /// Durable JSON manifest. Required with --apply.
    #[arg(long)]
    manifest_out: Option<PathBuf>,
    /// Permit the write to create a missing explicit destination.
    #[arg(long)]
    create_destination: bool,
    /// Print the sanitized, bounded page body during a dry run.
    #[arg(long)]
    show_body: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum DocumentFormat {
    Text,
    Markdown,
    Pdf,
    Docx,
    Pptx,
    Xlsx,
    Vtt,
    Srt,
}

impl DocumentFormat {
    fn detect(path: &Path) -> Result<Self> {
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match extension.as_str() {
            "txt" | "log" | "rst" | "csv" | "tsv" => Ok(Self::Text),
            "md" | "markdown" => Ok(Self::Markdown),
            "pdf" => Ok(Self::Pdf),
            "docx" => Ok(Self::Docx),
            "pptx" => Ok(Self::Pptx),
            "xlsx" => Ok(Self::Xlsx),
            "vtt" => Ok(Self::Vtt),
            "srt" => Ok(Self::Srt),
            _ => bail!(
                "unsupported document extension {extension:?}; supported: txt, log, rst, csv, tsv, md, markdown, pdf, docx, pptx, xlsx, vtt, srt"
            ),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Markdown => "markdown",
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Pptx => "pptx",
            Self::Xlsx => "xlsx",
            Self::Vtt => "vtt",
            Self::Srt => "srt",
        }
    }

    const fn needs_zip_preflight(self) -> bool {
        matches!(self, Self::Docx | Self::Pptx | Self::Xlsx)
    }
}

#[derive(Debug)]
struct DocumentPlan {
    source_path: String,
    source_filename: String,
    source_sha256: String,
    format: DocumentFormat,
    workspace: String,
    project: String,
    destination_path: String,
    title: String,
    body: String,
    import_key: String,
    extracted_bytes: usize,
    truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ManifestStatus {
    Planned,
    Written,
    Present,
    Failed,
}

#[derive(Debug, Serialize)]
struct DocumentManifest {
    import_version: &'static str,
    source_path: String,
    source_filename: String,
    source_sha256: String,
    format: DocumentFormat,
    workspace: String,
    project: String,
    destination_path: String,
    import_key: String,
    extracted_bytes: usize,
    truncated: bool,
    status: ManifestStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    page_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl DocumentManifest {
    fn from_plan(plan: &DocumentPlan) -> Self {
        Self {
            import_version: IMPORT_VERSION,
            source_path: plan.source_path.clone(),
            source_filename: plan.source_filename.clone(),
            source_sha256: plan.source_sha256.clone(),
            format: plan.format,
            workspace: plan.workspace.clone(),
            project: plan.project.clone(),
            destination_path: plan.destination_path.clone(),
            import_key: plan.import_key.clone(),
            extracted_bytes: plan.extracted_bytes,
            truncated: plan.truncated,
            status: ManifestStatus::Planned,
            page_id: None,
            error: None,
        }
    }

    fn write(&self, path: &Path) -> Result<()> {
        crate::atomic_write(path, serde_json::to_string_pretty(self)?.as_bytes())
            .with_context(|| format!("write document manifest {}", path.display()))
    }

    fn fail(&mut self, path: &Path, error: &anyhow::Error) -> Result<()> {
        self.status = ManifestStatus::Failed;
        self.error = Some(crate::mcp::preview(&format!("{error:#}")));
        self.write(path)
    }
}

pub(crate) async fn run(args: DocumentArgs) -> Result<()> {
    if args.apply {
        if args
            .workspace
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
            || args
                .project
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
        {
            bail!("--apply requires explicit --workspace and --project");
        }
        if args.manifest_out.is_none() {
            bail!("--apply requires --manifest-out <path>");
        }
    }

    crate::validate_manifest_destination(args.manifest_out.as_deref(), &[&args.file])?;
    let workspace = args
        .workspace
        .clone()
        .unwrap_or_else(|| "DRY-RUN-WORKSPACE".into());
    let project = args
        .project
        .clone()
        .unwrap_or_else(|| "DRY-RUN-PROJECT".into());
    let plan = plan_document(
        &args.file,
        &workspace,
        &project,
        &args.dest_prefix,
        args.title.as_deref(),
    )?;
    let mut manifest = DocumentManifest::from_plan(&plan);

    if !args.apply {
        if args.show_body {
            println!("--- {} ---\n{}", plan.destination_path, plan.body);
        }
        if let Some(path) = &args.manifest_out {
            manifest.write(path)?;
        } else {
            println!(
                "dry-run: {} ({}) -> {}/{}:{}; {} extracted bytes{}; no HTTP writes performed",
                plan.source_filename,
                plan.format.as_str(),
                plan.workspace,
                plan.project,
                plan.destination_path,
                plan.extracted_bytes,
                if plan.truncated { ", truncated" } else { "" }
            );
        }
        return Ok(());
    }

    let manifest_path = args
        .manifest_out
        .as_ref()
        .ok_or_else(|| anyhow!("--apply requires --manifest-out <path>"))?;
    manifest.write(manifest_path)?;
    let client = ImportClient::connect(
        &args.server_url,
        args.auth.auth_token_file.as_deref(),
        args.auth.data_dir.as_deref(),
    )?;
    if let Err(error) = preflight(&client, &plan, args.create_destination).await {
        manifest.fail(manifest_path, &error)?;
        return Err(error);
    }

    let tags = vec![
        "document-import".to_owned(),
        format!("format-{}", plan.format.as_str()),
    ];
    let write = McpWrite {
        workspace: &plan.workspace,
        project: &plan.project,
        project_id: None,
        path: &plan.destination_path,
        body: &plan.body,
        title: Some(&plan.title),
        kind: "document",
        tier: "semantic",
        tags: &tags,
        expires_at: None,
    };
    match client.mcp_write_page(&write, Precondition::Absent).await {
        Ok(page_id) => {
            manifest.status = ManifestStatus::Written;
            manifest.page_id = Some(page_id);
            manifest.write(manifest_path)?;
        }
        Err(error) if error.downcast_ref::<PreconditionFailed>().is_some() => {
            let current = match client
                .mcp_read_page(&plan.workspace, &plan.project, None, &plan.destination_path)
                .await
                .with_context(|| format!("reading {} after a refused write", plan.destination_path))
            {
                Ok(current) => current,
                Err(error) => {
                    manifest.fail(manifest_path, &error)?;
                    return Err(error);
                }
            };
            if let Some(error) = current.unverifiable(&plan.destination_path) {
                manifest.fail(manifest_path, &error)?;
                return Err(error);
            }
            if current.body != plan.body {
                let error = if is_import_of_same_file(&current.body, &plan) {
                    anyhow!(
                        "{path} already holds an import of this same file, but its text differs \
                         from what this run would write, so nothing was replaced. Redaction by the \
                         server, an older importer release, a different --title or a later edit \
                         can cause this. You can keep that page: the document is already imported. \
                         To write it again, run `ai-memory delete-page --workspace {workspace:?} \
                         --project {project:?} --path {path:?}` and rerun this import",
                        path = plan.destination_path,
                        workspace = plan.workspace,
                        project = plan.project,
                    )
                } else {
                    anyhow!(
                        "{} already holds a page this document import did not write; refusing to replace it",
                        plan.destination_path
                    )
                };
                manifest.fail(manifest_path, &error)?;
                return Err(error);
            }
            manifest.status = ManifestStatus::Present;
            manifest.page_id = current.page_id;
            manifest.write(manifest_path)?;
        }
        Err(error) => {
            manifest.fail(manifest_path, &error)?;
            return Err(error.context(format!("writing {}", plan.destination_path)));
        }
    }
    let outcome = match manifest.status {
        ManifestStatus::Written => "wrote",
        ManifestStatus::Present => "already had",
        status => bail!("document import ended in unexpected status {status:?}"),
    };
    println!(
        "import complete: {} {}/{}:{}",
        outcome, plan.workspace, plan.project, plan.destination_path
    );
    Ok(())
}

async fn preflight(
    client: &ImportClient,
    plan: &DocumentPlan,
    create_destination: bool,
) -> Result<()> {
    client.ensure_conditional_writes().await?;
    if !create_destination
        && !client
            .mcp_scope_exists(&plan.workspace, &plan.project)
            .await
    {
        bail!(
            "destination {}/{} must already exist (or pass --create-destination)",
            plan.workspace,
            plan.project
        );
    }
    Ok(())
}

fn plan_document(
    path: &Path,
    workspace: &str,
    project: &str,
    dest_prefix: &str,
    title: Option<&str>,
) -> Result<DocumentPlan> {
    let format = DocumentFormat::detect(path)?;
    let bytes = read_source(path)?;
    if format.needs_zip_preflight() {
        preflight_zip(&bytes)?;
    }
    let source_sha256 = hex_sha256(&bytes);
    let source_filename = source_filename(path)?;
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .map_or("document", |value| value);
    let title = one_line(&sanitize_external_text(title.unwrap_or(stem)), 200);
    let title = if title.is_empty() {
        "Imported document".to_owned()
    } else {
        title
    };
    let prefix = validate_dest_prefix(dest_prefix)?;
    // Redact before the 64-character cut so a credential in the file name
    // never leaks into the wiki path, git history, or manifest.
    let destination_path = format!(
        "{prefix}/{}-{source_sha256}.md",
        slugify(&one_line(&sanitize_external_text(stem), 64))
    );
    validate_planned_path(&destination_path, &prefix)?;

    let extracted = extract(format, path, &bytes)?;
    let extension = path.extension().unwrap_or_default();
    let normalized = if format == DocumentFormat::Markdown
        || extension.eq_ignore_ascii_case("csv")
        || extension.eq_ignore_ascii_case("tsv")
    {
        // Whitespace can carry Markdown syntax or delimited field data.
        // The page template supplies the final line ending.
        let mut text = extracted.replace("\r\n", "\n").replace('\r', "\n");
        if text.ends_with('\n') {
            text.pop();
        }
        text
    } else {
        // A DOCX can start directly with the first table row. PPTX slides
        // already have a generated heading before their extracted text.
        normalize_text(&extracted, format == DocumentFormat::Docx)
    };
    let sanitized = sanitize_external_text(&normalized);
    if sanitized.trim().is_empty() {
        let hint = if format == DocumentFormat::Pdf {
            "; image-only PDFs need OCR before import"
        } else {
            ""
        };
        bail!("document contained no extractable text{hint}");
    }
    let extracted_bytes = sanitized.len();
    let truncated = extracted_bytes > MAX_EXTRACTED_BYTES;
    let extracted = if truncated {
        let suffix = format!(
            "\n\n[Document truncated by ai-memory-importer after {MAX_EXTRACTED_BYTES} bytes.]"
        );
        let budget = MAX_EXTRACTED_BYTES.saturating_sub(suffix.len());
        format!("{}{}", crate::truncate_utf8(&sanitized, budget), suffix)
    } else {
        sanitized
    };
    let import_key = document_key(format, &source_sha256);
    let body = render_page(
        &title,
        &source_filename,
        format,
        &source_sha256,
        &extracted,
        &import_key,
    );
    Ok(DocumentPlan {
        source_path: path.display().to_string(),
        source_filename,
        source_sha256,
        format,
        workspace: workspace.to_owned(),
        project: project.to_owned(),
        destination_path,
        title,
        body,
        import_key,
        extracted_bytes,
        truncated,
    })
}

#[cfg(unix)]
fn read_source(path: &Path) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect source document {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        bail!("source document must be a regular file, not a symlink");
    }
    if metadata.len() > MAX_SOURCE_BYTES {
        bail!(
            "source document is {} bytes; maximum is {MAX_SOURCE_BYTES}",
            metadata.len()
        );
    }
    let mut options = OpenOptions::new();
    options.read(true);
    use std::os::unix::fs::OpenOptionsExt as _;
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut file = options
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    let opened_metadata = file.metadata()?;
    if !opened_metadata.is_file() {
        bail!("source document changed before it could be read");
    }
    use std::os::unix::fs::MetadataExt as _;
    if metadata.dev() != opened_metadata.dev() || metadata.ino() != opened_metadata.ino() {
        bail!("source document changed before it could be read");
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.by_ref()
        .take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SOURCE_BYTES {
        bail!("source document grew past the {MAX_SOURCE_BYTES}-byte maximum while reading");
    }
    Ok(bytes)
}

#[cfg(not(unix))]
fn read_source(_path: &Path) -> Result<Vec<u8>> {
    bail!(
        "document import is unavailable on this platform because stable no-follow source identity cannot be guaranteed"
    )
}

fn source_filename(path: &Path) -> Result<String> {
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("source document path needs a file name"))?
        .to_string_lossy();
    let name = one_line(&sanitize_external_text(&name), 200);
    if name.is_empty() {
        bail!("source document file name is empty after sanitization");
    }
    Ok(name)
}

fn extract(format: DocumentFormat, _path: &Path, bytes: &[u8]) -> Result<String> {
    match format {
        DocumentFormat::Text | DocumentFormat::Markdown => {
            if bytes.len() > MAX_WORKING_TEXT_BYTES {
                bail!("text document exceeds the {MAX_WORKING_TEXT_BYTES}-byte extraction limit");
            }
            let text = String::from_utf8(bytes.to_vec())
                .context("text and Markdown documents must be UTF-8")?;
            // Editors that save UTF-8 with a BOM (Notepad, VS Code's `utf8bom`
            // encoding, Excel's "CSV UTF-8" export) put one here.
            // `extract_transcript` already strips it; without this it reaches
            // the page body, where `# Overview` stops being a heading. Neither
            // `normalize_text` nor `sanitize_external_text` removes it: U+FEFF
            // is neither whitespace nor a control character, so a trim misses it.
            Ok(text.trim_start_matches('\u{feff}').to_owned())
        }
        DocumentFormat::Pdf => extract_pdf(bytes),
        DocumentFormat::Docx => extract_docx(bytes),
        DocumentFormat::Pptx => extract_pptx(bytes),
        DocumentFormat::Xlsx => extract_xlsx(bytes),
        DocumentFormat::Vtt => extract_transcript(bytes, true),
        DocumentFormat::Srt => extract_transcript(bytes, false),
    }
}

fn extract_pdf(bytes: &[u8]) -> Result<String> {
    std::panic::catch_unwind(|| extract_pdf_inner(bytes))
        .map_err(|_| anyhow!("PDF text extractor panicked on the input; refusing the document"))?
}

fn has_extractable_text(raw: &str) -> bool {
    !sanitize_external_text(&normalize_text(raw, false))
        .trim()
        .is_empty()
}

fn extract_pdf_inner(bytes: &[u8]) -> Result<String> {
    extract_pdf_inner_with_limit(bytes, MAX_PDF_STREAM_BYTES)
}

fn extract_pdf_inner_with_limit(bytes: &[u8], max_stream_bytes: usize) -> Result<String> {
    let options = lopdf::LoadOptions::with_max_decompressed_size(max_stream_bytes);
    let document = lopdf::Document::load_mem_with_options(bytes, options).context("open PDF")?;
    let pages = document.get_pages();
    let page_count = pages.len();
    if page_count > MAX_PDF_PAGES {
        bail!("PDF has {page_count} pages; maximum is {MAX_PDF_PAGES}");
    }
    let mut output = String::new();
    let mut has_text = false;
    for (index, page_number) in pages.keys().enumerate() {
        let page = document
            .extract_text_with_limit(&[*page_number], max_stream_bytes)
            .with_context(|| format!("extract PDF page {}", index + 1))?;
        has_text |= has_extractable_text(&page);
        push_bounded(&mut output, &format!("## Page {}\n\n", index + 1))?;
        push_bounded(&mut output, &page)?;
        push_bounded(&mut output, "\n\n")?;
    }
    // Generated page headings do not count as extractable text.
    if !has_text {
        output.clear();
    }
    Ok(output)
}

fn extract_docx(bytes: &[u8]) -> Result<String> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).context("open DOCX archive")?;
    let mut output = String::new();
    let mut saw_part = false;
    let mut has_text = false;
    for (name, heading) in [
        ("word/document.xml", None),
        ("word/footnotes.xml", Some("## Footnotes\n\n")),
        ("word/endnotes.xml", Some("## Endnotes\n\n")),
    ] {
        let Some(xml) = read_zip_entry(&mut archive, name)? else {
            continue;
        };
        saw_part = true;
        let text = xml_text(&xml)?;
        let part_has_text = has_extractable_text(&text);
        has_text |= part_has_text;
        if let Some(heading) = heading {
            if !part_has_text {
                continue;
            }
            push_bounded(&mut output, heading)?;
        }
        push_bounded(&mut output, &text)?;
        push_bounded(&mut output, "\n\n")?;
    }
    if !saw_part {
        bail!("DOCX archive has no word/document.xml text");
    }
    if !has_text {
        output.clear();
    }
    Ok(output)
}

fn extract_pptx(bytes: &[u8]) -> Result<String> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).context("open PPTX archive")?;
    let presentation = read_zip_entry(&mut archive, "ppt/presentation.xml")?
        .ok_or_else(|| anyhow!("PPTX archive has no presentation metadata"))?;
    let relationships = read_zip_entry(&mut archive, "ppt/_rels/presentation.xml.rels")?
        .ok_or_else(|| anyhow!("PPTX archive has no presentation relationships"))?;
    let slides = pptx_slide_order(&presentation, &relationships)?;
    let mut output = String::new();
    let mut has_text = false;
    for (position, name) in slides.into_iter().enumerate() {
        let Some(xml) = read_zip_entry(&mut archive, &name)? else {
            bail!("PPTX slide relationship points to missing entry {name:?}");
        };
        let slide_text = xml_text(&xml)?;
        // Keep visible slide numbers in the output, but a scanned deck with
        // automatic numbering still has no text to import. Only check again
        // while looking for the first content and a field could be present.
        if !has_text && has_extractable_text(&slide_text) {
            has_text = !xml.contains("fld") || has_extractable_text(&xml_text_part(&xml, true)?);
        }
        push_bounded(&mut output, &format!("## Slide {}\n\n", position + 1))?;
        push_bounded(&mut output, &slide_text)?;
        push_bounded(&mut output, "\n\n")?;
        let filename = name
            .strip_prefix("ppt/slides/")
            .ok_or_else(|| anyhow!("unsafe PPTX slide part {name:?}"))?;
        let relationships = format!("ppt/slides/_rels/{filename}.rels");
        if let Some(xml) = read_zip_entry(&mut archive, &relationships)?
            && let Some(notes) = pptx_notes_target(&xml)?
            && let Some(xml) = read_zip_entry(&mut archive, &notes)?
        {
            let text = xml_text_part(&xml, true)?;
            if has_extractable_text(&text) {
                has_text = true;
                push_bounded(&mut output, "### Speaker notes\n\n")?;
                push_bounded(&mut output, &text)?;
                push_bounded(&mut output, "\n\n")?;
            }
        }
    }
    if !has_text {
        output.clear();
    }
    Ok(output)
}

fn extract_xlsx(bytes: &[u8]) -> Result<String> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).context("open XLSX archive")?;
    let workbook = read_zip_entry(&mut archive, "xl/workbook.xml")?
        .ok_or_else(|| anyhow!("XLSX archive has no workbook metadata"))?;
    let relationships = read_zip_entry(&mut archive, "xl/_rels/workbook.xml.rels")?
        .ok_or_else(|| anyhow!("XLSX archive has no workbook relationships"))?;
    let sheets = xlsx_sheet_order(&workbook, &relationships)?;
    if sheets.len() > MAX_SHEETS {
        bail!(
            "XLSX workbook has {} sheets; maximum is {MAX_SHEETS}",
            sheets.len()
        );
    }
    let shared_strings = match read_zip_entry(&mut archive, "xl/sharedStrings.xml")? {
        Some(xml) => xlsx_shared_strings(&xml)?,
        None => Vec::new(),
    };
    let styles = read_zip_entry(&mut archive, "xl/styles.xml")?;
    let dates = XlsxDates::parse(&workbook, styles.as_deref());
    let mut output = String::new();
    let mut cells = 0_usize;
    let mut has_text = false;
    for (name, path) in sheets {
        let xml = read_zip_entry(&mut archive, &path)?.ok_or_else(|| {
            anyhow!("XLSX worksheet relationship points to missing entry {path:?}")
        })?;
        push_bounded(
            &mut output,
            // Redact before the cut, like a long cell: the cut can leave a
            // token prefix the document-wide pass no longer recognizes.
            &format!(
                "## Sheet: {}\n\n",
                one_line(&sanitize_external_text(&name), 120)
            ),
        )?;
        has_text |= extract_xlsx_sheet(&xml, &shared_strings, &dates, &mut cells, &mut output)?;
        push_bounded(&mut output, "\n")?;
    }
    if !has_text {
        output.clear();
    }
    Ok(output)
}

fn pptx_slide_order(presentation: &str, relationships: &str) -> Result<Vec<String>> {
    let targets = office_relationships(relationships, "/slide", pptx_slide_target)?;
    let mut reader = NsReader::from_str(presentation);
    let mut slides = Vec::new();
    loop {
        match reader
            .read_event()
            .context("parse PPTX presentation metadata")?
        {
            Event::Start(tag) | Event::Empty(tag) if tag.local_name().as_ref() == "sldId" => {
                // PowerPoint section entries refer to slides by numeric ID.
                // PresentationML slide IDs carry the package relationship.
                // https://learn.microsoft.com/en-us/openspecs/office_standards/ms-pptx/5bd8a237-8753-4d05-b757-c5e84e5d1ba6
                let (ResolveResult::Bound(namespace), _) =
                    reader.resolver().resolve_element(tag.name())
                else {
                    continue;
                };
                let uri = quick_xml::escape::unescape(namespace.as_ref())
                    .context("decode PresentationML namespace")?;
                if !matches!(
                    uri.as_ref(),
                    "http://schemas.openxmlformats.org/presentationml/2006/main"
                        | "http://purl.oclc.org/ooxml/presentationml/main"
                ) {
                    continue;
                }
                let id = required_office_relationship_id(&reader, &tag, "PPTX slide id")?;
                let target = targets
                    .get(&id)
                    .ok_or_else(|| anyhow!("PPTX slide id {id:?} has no slide relationship"))?;
                slides.push(target.clone());
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if slides.is_empty() {
        bail!("PPTX presentation contains no ordered slides");
    }
    Ok(slides)
}

fn xlsx_sheet_order(workbook: &str, relationships: &str) -> Result<Vec<(String, String)>> {
    let targets = office_relationships(relationships, "/worksheet", xlsx_sheet_target)?;
    let mut reader = NsReader::from_str(workbook);
    let mut sheets = Vec::new();
    loop {
        match reader
            .read_event()
            .context("parse XLSX workbook metadata")?
        {
            Event::Start(tag) | Event::Empty(tag) if tag.local_name().as_ref() == "sheet" => {
                let name = required_attribute(&tag, "name", "XLSX sheet name")?;
                let id = required_office_relationship_id(&reader, &tag, "XLSX sheet id")?;
                // `<sheets>` lists chartsheets and dialogsheets alongside worksheets;
                // only the relationship type tells them apart, so skip the ones that
                // carry no worksheet relationship instead of failing the whole import.
                let Some(target) = targets.get(&id) else {
                    continue;
                };
                sheets.push((name, target.clone()));
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if sheets.is_empty() {
        bail!("XLSX workbook contains no worksheets");
    }
    Ok(sheets)
}

fn office_relationships(
    xml: &str,
    type_suffix: &str,
    normalize_target: fn(&str) -> Result<String>,
) -> Result<HashMap<String, String>> {
    let mut reader = XmlReader::from_str(xml);
    let mut relationships = HashMap::new();
    loop {
        match reader.read_event().context("parse Office relationships")? {
            Event::Start(tag) | Event::Empty(tag)
                if tag.local_name().as_ref() == "Relationship" =>
            {
                let relation_type = required_attribute(&tag, "Type", "relationship type")?;
                if !relation_type.ends_with(type_suffix) {
                    continue;
                }
                let id = required_attribute(&tag, "Id", "relationship id")?;
                let target = required_attribute(&tag, "Target", "relationship target")?;
                if relationships
                    .insert(id.clone(), normalize_target(&target)?)
                    .is_some()
                {
                    bail!("Office relationships contain duplicate id {id:?}");
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(relationships)
}

fn pptx_slide_target(target: &str) -> Result<String> {
    let filename = target
        .strip_prefix("slides/")
        .or_else(|| target.strip_prefix("/ppt/slides/"))
        .ok_or_else(|| anyhow!("unsafe PPTX slide relationship target"))?;
    // The Open XML SDK uses an unnumbered part name for its first slide.
    if filename != "slide.xml" {
        numbered_part(filename, "slide", ".xml")?;
    }
    Ok(format!("ppt/slides/{filename}"))
}

fn xlsx_sheet_target(target: &str) -> Result<String> {
    let filename = target
        .strip_prefix("worksheets/")
        .or_else(|| target.strip_prefix("/xl/worksheets/"))
        .ok_or_else(|| anyhow!("unsafe XLSX worksheet relationship target"))?;
    // The Open XML SDK uses an unnumbered part name for its first worksheet.
    if filename == "sheet.xml" {
        return Ok("xl/worksheets/sheet.xml".into());
    }
    let number = numbered_part(filename, "sheet", ".xml")?;
    Ok(format!("xl/worksheets/sheet{number}.xml"))
}

fn numbered_part<'a>(value: &'a str, prefix: &str, suffix: &str) -> Result<&'a str> {
    value
        .strip_prefix(prefix)
        .and_then(|value| value.strip_suffix(suffix))
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or_else(|| anyhow!("unsafe numbered Office part {value:?}"))
}

fn required_attribute(
    tag: &quick_xml::events::BytesStart<'_>,
    local_name: &str,
    description: &str,
) -> Result<String> {
    for attribute in tag.attributes() {
        let attribute = attribute.context("parse Office XML attribute")?;
        if attribute.key.local_name().as_ref() == local_name {
            return Ok(attribute
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                .into_owned());
        }
    }
    bail!("missing {description}")
}

fn required_office_relationship_id(
    reader: &NsReader<&[u8]>,
    tag: &quick_xml::events::BytesStart<'_>,
    description: &str,
) -> Result<String> {
    let mut found = None;
    for attribute in tag.attributes() {
        let attribute = attribute.context("parse Office XML attribute")?;
        let (namespace, local_name) = reader.resolver().resolve_attribute(attribute.key);
        if local_name.as_ref() != "id" {
            continue;
        }
        if let ResolveResult::Bound(ns) = namespace {
            // NamespaceResolver retains the raw XML attribute value, including
            // character references, so resolve those before comparing the URI.
            let raw = ns.as_ref();
            let uri = quick_xml::escape::unescape(raw).context("decode Office namespace")?;
            if uri == "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                || uri == "http://purl.oclc.org/ooxml/officeDocument/relationships"
            {
                let value = attribute
                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                    .into_owned();
                if found.replace(value).is_some() {
                    bail!("duplicate {description}");
                }
            }
        }
    }
    found.ok_or_else(|| anyhow!("missing {description}"))
}

/// Characters kept from one XLSX cell, after flattening it to one line.
const MAX_XLSX_CELL_CHARS: usize = 4_096;

/// One cell as a single bounded line. A cell long enough to be cut is redacted
/// first: the cut can leave the start of a private key or a shortened token
/// that the document-wide pass no longer recognizes.
fn xlsx_cell_text(text: &str) -> String {
    if text.chars().count() > MAX_XLSX_CELL_CHARS {
        one_line(&sanitize_external_text(text), MAX_XLSX_CELL_CHARS)
    } else {
        one_line(text, MAX_XLSX_CELL_CHARS)
    }
}

// Decode each string after XML references resolve, before joining rich-text
// runs. Two separately formatted fragments can spell a literal _x000D_.
// https://learn.microsoft.com/en-us/openspecs/office_standards/ms-oi29500/d34ae755-c53f-4a44-a363-c6dd3ee018a4
fn decode_xlsx_run(value: &mut String, start: usize) {
    let Some(mut rest) = value.get(start..).filter(|run| run.contains("_x")) else {
        return;
    };
    let mut decoded = String::with_capacity(rest.len());
    while let Some((prefix, code)) = rest.split_once("_x") {
        decoded.push_str(prefix);
        if matches!(code.get(..5), Some("000D_" | "000d_")) {
            decoded.push('\r');
            rest = &code[5..];
        } else if matches!(code.get(..5), Some("005F_" | "005f_"))
            && let Some(literal) = code.get(5..11)
            && literal.starts_with('x')
            && literal.ends_with('_')
            && literal.as_bytes()[1..5].iter().all(u8::is_ascii_hexdigit)
        {
            // _x005F_ protects the leading underscore of a literal _xHHHH_.
            decoded.push('_');
            decoded.push_str(literal);
            rest = &code[11..];
        } else {
            decoded.push_str("_x");
            rest = code;
        }
    }
    decoded.push_str(rest);
    value.truncate(start);
    value.push_str(&decoded);
}

fn xlsx_shared_strings(xml: &str) -> Result<Vec<String>> {
    let mut reader = XmlReader::from_str(xml);
    // An empty <si/> still occupies an index in the shared string table.
    reader.config_mut().expand_empty_elements = true;
    let mut strings = Vec::new();
    let mut current = None::<String>;
    let mut text_start = None;
    // SpreadsheetML phonetic runs annotate the base text (ISO/IEC 29500-1
    // §18.4.6). Keep reading their XML so the normal nesting checks still run.
    let mut phonetic_depth = 0_usize;
    loop {
        match reader.read_event().context("parse XLSX shared strings")? {
            Event::Start(tag) if tag.local_name().as_ref() == "si" => {
                if current.is_some() {
                    bail!("nested XLSX shared string entry");
                }
                current = Some(String::new());
            }
            Event::Start(tag) if tag.local_name().as_ref() == "rPh" => phonetic_depth += 1,
            Event::End(tag) if tag.local_name().as_ref() == "rPh" => phonetic_depth -= 1,
            Event::Start(tag) if tag.local_name().as_ref() == "t" => {
                text_start = current.as_ref().map(String::len);
            }
            Event::Text(text) if text_start.is_some() && phonetic_depth == 0 => {
                if let Some(current) = current.as_mut() {
                    push_bounded(current, &text.xml10_content())?;
                }
            }
            Event::CData(text) if text_start.is_some() && phonetic_depth == 0 => {
                if let Some(current) = current.as_mut() {
                    push_bounded(current, &text.xml10_content())?;
                }
            }
            Event::GeneralRef(reference) if text_start.is_some() => {
                if let Some(current) = current.as_mut() {
                    let decoded = xml_reference(&reference)?;
                    if phonetic_depth == 0 {
                        push_bounded(current, &decoded)?;
                    }
                }
            }
            Event::End(tag) if tag.local_name().as_ref() == "t" => {
                if let (Some(value), Some(start)) = (current.as_mut(), text_start.take()) {
                    decode_xlsx_run(value, start);
                }
            }
            Event::End(tag) if tag.local_name().as_ref() == "si" => {
                strings.push(xlsx_cell_text(&current.take().unwrap_or_default()));
                if strings.len() > MAX_SHARED_STRINGS {
                    bail!("XLSX exceeds the {MAX_SHARED_STRINGS}-shared-string limit");
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if current.is_some() {
        bail!("unterminated XLSX shared string entry");
    }
    Ok(strings)
}

fn extract_xlsx_sheet(
    xml: &str,
    shared_strings: &[String],
    dates: &XlsxDates,
    cells: &mut usize,
    output: &mut String,
) -> Result<bool> {
    extract_xlsx_sheet_with_limit(
        xml,
        shared_strings,
        dates,
        cells,
        output,
        MAX_WORKING_TEXT_BYTES,
    )
}

/// Column index of an A1-style cell reference. `A` is 0 and `XFD` is 16383.
fn xlsx_column_index(reference: &str) -> Option<u32> {
    let mut index: u32 = 0;
    let mut letters = 0u32;
    for byte in reference.bytes() {
        if !byte.is_ascii_alphabetic() {
            break;
        }
        // Excel column names are at most three letters.
        if letters == 3 {
            return None;
        }
        letters += 1;
        index = index
            .checked_mul(26)?
            .checked_add(u32::from(byte.to_ascii_uppercase() - b'A') + 1)?;
    }
    (letters > 0).then(|| index.checked_sub(1)).flatten()
}

#[derive(Default)]
struct XlsxCellMeta {
    kind: Option<String>,
    column: Option<u32>,
    style: Option<usize>,
}

fn xlsx_cell_meta(tag: &quick_xml::events::BytesStart<'_>) -> Result<XlsxCellMeta> {
    let mut meta = XlsxCellMeta::default();
    for attribute in tag.attributes() {
        let attribute = attribute.context("parse XLSX cell attribute")?;
        match attribute.key.local_name().as_ref() {
            "t" => {
                meta.kind = Some(
                    attribute
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                        .into_owned(),
                );
            }
            "r" => {
                let reference = attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0)?;
                meta.column = xlsx_column_index(&reference);
            }
            "s" => {
                let style = attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0)?;
                meta.style = style.parse().ok();
            }
            _ => {}
        }
    }
    Ok(meta)
}

/// How many omitted columns to emit before this cell.
///
/// Cells without a reference stay sequential. A backwards or duplicate
/// reference emits nothing extra. A gap past [`MAX_OFFICE_OMITTED_COLUMNS`]
/// stays a single separator.
fn xlsx_omitted_columns(expected: u32, column: u32) -> u32 {
    let Some(gap) = column.checked_sub(expected) else {
        return 0;
    };
    if gap > MAX_OFFICE_OMITTED_COLUMNS {
        0
    } else {
        gap
    }
}

fn push_xlsx_cell(
    output: &mut String,
    row_cells: &mut usize,
    next_column: &mut u32,
    column: Option<u32>,
    value: &str,
    max_output_bytes: usize,
) -> Result<()> {
    // An omitted r means the next column, starting at A in each row (MS-OI29500 §2.1.590c).
    // https://learn.microsoft.com/en-us/openspecs/office_standards/ms-oi29500/2fd4e47f-0965-4c60-95bd-cff980b6c325
    let column = column.unwrap_or(*next_column);
    let mut leading = *row_cells == 0;
    for _ in 0..xlsx_omitted_columns(*next_column, column) {
        push_bounded_with_limit(
            output,
            if leading { "    " } else { "\t" },
            max_output_bytes,
        )?;
        leading = false;
        *row_cells += 1;
    }
    push_bounded_with_limit(
        output,
        if leading { "    " } else { "\t" },
        max_output_bytes,
    )?;
    if !value.is_empty() {
        push_bounded_with_limit(output, value, max_output_bytes)?;
    }
    *row_cells += 1;
    *next_column = column.saturating_add(1);
    Ok(())
}

// A row without a usable index follows the previous row.
// https://learn.microsoft.com/en-us/openspecs/office_standards/ms-oi29500/5cf07e31-6868-4d0c-b0e8-6de69c57569f
fn xlsx_row_number(tag: &quick_xml::events::BytesStart<'_>, next: u32) -> Result<u32> {
    if let Some(index) = tag.try_get_attribute("r")?
        && let Ok(row) = index
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
            .trim()
            .parse::<u32>()
        && (1..=1_048_576).contains(&row)
    {
        return Ok(row);
    }
    Ok(next)
}

fn extract_xlsx_sheet_with_limit(
    xml: &str,
    shared_strings: &[String],
    dates: &XlsxDates,
    cells: &mut usize,
    output: &mut String,
    max_output_bytes: usize,
) -> Result<bool> {
    let mut reader = XmlReader::from_str(xml);
    let mut next_row = 1_u32;
    let mut previous_row_had_cells = false;
    let mut gap_before_row = false;
    let mut row_cells = None::<usize>;
    let mut next_column = 0;
    let mut cell = None::<(XlsxCellMeta, String)>;
    let mut value_start = None;
    let mut has_text = false;
    // Inline strings use the same phonetic markup as shared strings.
    let mut phonetic_depth = 0_usize;
    loop {
        let event = reader.read_event().context("parse XLSX worksheet")?;
        // Wait for the first cell. An explicitly empty row already supplies
        // the separator, even when the writer omits more rows on either side.
        if gap_before_row
            && let Event::Start(tag) | Event::Empty(tag) = &event
            && tag.local_name().as_ref() == "c"
        {
            push_bounded_with_limit(output, "    \n", max_output_bytes)?;
            gap_before_row = false;
        }
        match event {
            Event::Start(ref tag) | Event::Empty(ref tag) if tag.local_name().as_ref() == "row" => {
                if row_cells.is_some() {
                    bail!("nested XLSX row");
                }
                let row = xlsx_row_number(tag, next_row)?;
                // normalize_text keeps just one blank line for any size gap.
                gap_before_row = previous_row_had_cells && row > next_row;
                next_row = row.saturating_add(1);
                if matches!(event, Event::Empty(_)) {
                    previous_row_had_cells = false;
                    push_bounded_with_limit(output, "    \n", max_output_bytes)?;
                } else {
                    row_cells = Some(0);
                    next_column = 0;
                }
            }
            Event::Start(tag) if tag.local_name().as_ref() == "c" => {
                if cell.is_some() {
                    bail!("nested XLSX cell");
                }
                *cells = cells
                    .checked_add(1)
                    .ok_or_else(|| anyhow!("XLSX cell count overflow"))?;
                if *cells > MAX_SPREADSHEET_CELLS {
                    bail!("XLSX exceeds the {MAX_SPREADSHEET_CELLS}-cell extraction limit");
                }
                cell = Some((xlsx_cell_meta(&tag)?, String::new()));
            }
            Event::Empty(tag) if tag.local_name().as_ref() == "c" => {
                *cells = cells
                    .checked_add(1)
                    .ok_or_else(|| anyhow!("XLSX cell count overflow"))?;
                if *cells > MAX_SPREADSHEET_CELLS {
                    bail!("XLSX exceeds the {MAX_SPREADSHEET_CELLS}-cell extraction limit");
                }
                let column = xlsx_cell_meta(&tag)?.column;
                let row_cells = row_cells
                    .as_mut()
                    .ok_or_else(|| anyhow!("XLSX cell appears outside a row"))?;
                push_xlsx_cell(
                    output,
                    row_cells,
                    &mut next_column,
                    column,
                    "",
                    max_output_bytes,
                )?;
            }
            Event::Start(tag) if tag.local_name().as_ref() == "rPh" => phonetic_depth += 1,
            Event::End(tag) if tag.local_name().as_ref() == "rPh" => phonetic_depth -= 1,
            Event::Start(tag) if matches!(tag.local_name().as_ref(), "v" | "t") => {
                value_start = cell.as_ref().map(|(_, value)| value.len());
            }
            Event::Text(text) if value_start.is_some() && phonetic_depth == 0 => {
                if let Some((_, value)) = cell.as_mut() {
                    push_bounded(value, &text.xml10_content())?;
                }
            }
            Event::CData(text) if value_start.is_some() && phonetic_depth == 0 => {
                if let Some((_, value)) = cell.as_mut() {
                    push_bounded(value, &text.xml10_content())?;
                }
            }
            Event::GeneralRef(reference) if value_start.is_some() => {
                if let Some((_, value)) = cell.as_mut() {
                    let decoded = xml_reference(&reference)?;
                    if phonetic_depth == 0 {
                        push_bounded(value, &decoded)?;
                    }
                }
            }
            Event::End(tag) if matches!(tag.local_name().as_ref(), "v" | "t") => {
                // A formula's cached string uses <v> instead of <t>. Other
                // <v> elements hold numbers, shared-string indices, etc.
                if let (Some((meta, value)), Some(start)) = (cell.as_mut(), value_start.take())
                    && (tag.local_name().as_ref() == "t" || meta.kind.as_deref() == Some("str"))
                {
                    decode_xlsx_run(value, start);
                }
            }
            Event::End(tag) if tag.local_name().as_ref() == "c" => {
                let (meta, raw) = cell
                    .take()
                    .ok_or_else(|| anyhow!("XLSX cell ended without a start"))?;
                // A blank <c t="s"></c> has no index to look up, just like <c t="s"/>.
                // https://www.w3.org/TR/xml/#sec-starttags
                let value: Cow<'_, str> = if raw.is_empty() {
                    Cow::Borrowed("")
                } else if meta.kind.as_deref() == Some("s") {
                    let index = raw
                        .parse::<usize>()
                        .context("XLSX shared-string cell has a non-numeric index")?;
                    Cow::Borrowed(
                        shared_strings
                            .get(index)
                            .ok_or_else(|| {
                                anyhow!("XLSX shared-string index {index} is out of range")
                            })?
                            .as_str(),
                    )
                } else if meta.kind.as_deref() == Some("b") {
                    // Stored as 1 or 0, shown as TRUE or FALSE in the sheet.
                    Cow::Owned(match raw.as_str() {
                        "1" => "TRUE".to_owned(),
                        "0" => "FALSE".to_owned(),
                        other => xlsx_cell_text(other),
                    })
                } else if matches!(meta.kind.as_deref(), None | Some("n"))
                    && let Some(date) = dates.text(meta.style, &raw)
                {
                    Cow::Owned(date)
                } else {
                    Cow::Owned(xlsx_cell_text(&raw))
                };
                has_text |= has_extractable_text(&value);
                let row_cells = row_cells
                    .as_mut()
                    .ok_or_else(|| anyhow!("XLSX cell appears outside a row"))?;
                push_xlsx_cell(
                    output,
                    row_cells,
                    &mut next_column,
                    meta.column,
                    &value,
                    max_output_bytes,
                )?;
            }
            Event::End(tag) if tag.local_name().as_ref() == "row" => {
                let cells_in_row = row_cells
                    .take()
                    .ok_or_else(|| anyhow!("XLSX row ended without a start"))?;
                previous_row_had_cells = cells_in_row > 0;
                if !previous_row_had_cells {
                    push_bounded_with_limit(output, "    ", max_output_bytes)?;
                }
                push_bounded_with_limit(output, "\n", max_output_bytes)?;
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if row_cells.is_some() || cell.is_some() {
        bail!("unterminated XLSX row or cell");
    }
    Ok(has_text)
}

fn pptx_notes_target(relationships: &str) -> Result<Option<String>> {
    let mut reader = XmlReader::from_str(relationships);
    loop {
        match reader
            .read_event()
            .context("parse PPTX slide relationships")?
        {
            Event::Start(tag) | Event::Empty(tag)
                if tag.local_name().as_ref() == "Relationship" =>
            {
                let mut relation_type = None;
                let mut target = None;
                for attribute in tag.attributes() {
                    let attribute = attribute.context("parse PPTX relationship attribute")?;
                    match attribute.key.local_name().as_ref() {
                        "Type" => {
                            relation_type = Some(
                                attribute
                                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                                    .into_owned(),
                            )
                        }
                        "Target" => {
                            target = Some(
                                attribute
                                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                                    .into_owned(),
                            )
                        }
                        _ => {}
                    }
                }
                if relation_type
                    .as_deref()
                    .is_some_and(|value| value.ends_with("/notesSlide"))
                {
                    let target =
                        target.ok_or_else(|| anyhow!("PPTX notes relationship has no target"))?;
                    let filename = target
                        .strip_prefix("../notesSlides/")
                        .or_else(|| target.strip_prefix("/ppt/notesSlides/"))
                        .ok_or_else(|| anyhow!("unsafe PPTX notes relationship target"))?;
                    if filename != "notesSlide.xml"
                        && numbered_part(filename, "notesSlide", ".xml").is_err()
                    {
                        bail!("unsafe PPTX notes relationship target");
                    }
                    return Ok(Some(format!("ppt/notesSlides/{filename}")));
                }
            }
            Event::Eof => return Ok(None),
            _ => {}
        }
    }
}

fn extract_transcript(bytes: &[u8], webvtt: bool) -> Result<String> {
    let text = std::str::from_utf8(bytes).context("transcript must be UTF-8")?;
    let mut output = String::new();
    let normalized = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    // A separator line holding only spaces or a tab still ends a cue; read as
    // text it merged two cues and leaked the next one's number and timing
    // line into the transcript.
    let normalized = normalized
        .split('\n')
        .map(|line| if line.trim().is_empty() { "" } else { line })
        .collect::<Vec<_>>()
        .join("\n");
    for (block_index, block) in normalized.split("\n\n").enumerate() {
        // Blocks can be separated by more than one blank line (WebVTT allows
        // any number: https://www.w3.org/TR/webvtt1/#file-structure), so
        // splitting on a single one can leave a blank line atop the next block.
        let lines = block
            .lines()
            .map(str::trim)
            .skip_while(|line| line.is_empty())
            .collect::<Vec<_>>();
        let Some(first) = lines.first().copied() else {
            continue;
        };
        if webvtt && block_index == 0 && first.starts_with("WEBVTT") {
            continue;
        }
        let timing_index = if is_timing_line(first) {
            Some(0)
        } else if lines.get(1).is_some_and(|line| is_timing_line(line)) {
            Some(1)
        } else {
            None
        };
        // A timing line on line two makes the first line a cue identifier,
        // even when it looks like metadata. https://www.w3.org/TR/webvtt1/#collect-a-webvtt-block
        let comment = first == "NOTE" || first.starts_with("NOTE ") || first.starts_with("NOTE\t");
        if webvtt && timing_index.is_none() && (matches!(first, "STYLE" | "REGION") || comment) {
            continue;
        }
        let payload_start = timing_index.map_or(0, |index| index + 1);
        // Ruby text can cross line breaks, but never a cue boundary.
        let mut cue = String::new();
        let mut ruby = Vec::new();
        for line in &lines[payload_start..] {
            if !line.is_empty() {
                append_transcript_markup(line, webvtt, &mut cue, &mut ruby);
                push_bounded(&mut cue, "\n")?;
            }
        }
        for line in cue.lines() {
            push_bounded(&mut output, line.trim())?;
            push_bounded(&mut output, "\n")?;
        }
        if !output.is_empty() && !output.ends_with("\n\n") {
            push_bounded(&mut output, "\n")?;
        }
    }
    Ok(output)
}

fn is_timing_line(line: &str) -> bool {
    let Some((start, end)) = line.split_once("-->") else {
        return false;
    };
    let looks_like_timestamp = |value: &str| {
        let value = value.split_whitespace().next().unwrap_or_default();
        value.contains(':')
            && value.bytes().any(|byte| byte.is_ascii_digit())
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b':' | b'.' | b','))
    };
    looks_like_timestamp(start) && looks_like_timestamp(end)
}

fn append_transcript_markup(
    line: &str,
    webvtt: bool,
    output: &mut String,
    ruby: &mut Vec<Option<usize>>,
) {
    // WebVTT uses HTML character references in text (not attribute) context:
    // https://www.w3.org/TR/webvtt1/#webvtt-cue-text-parsing-rules
    // Decode original text segments once: escaped tags remain literal, and
    // removing markup cannot join fragments into a new character reference.
    let push_text = |output: &mut String, text: &str| {
        if webvtt {
            output.push_str(&htmlize::unescape(text));
        } else {
            // Subtitle tools store position and style in `{\an8}` blocks that
            // players apply instead of showing. Other braces are cue text.
            let mut rest = text;
            while let Some((before, block)) = rest.split_once("{\\")
                && let Some((_, after)) = block.split_once('}')
            {
                output.push_str(before);
                rest = after;
            }
            output.push_str(rest);
        }
    };
    let mut rest = line;
    while let Some(start) = rest.find('<') {
        push_text(output, &rest[..start]);
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('>') else {
            push_text(output, &rest[start..]);
            return;
        };
        let candidate = &after_start[..end];
        if !is_transcript_tag(candidate, webvtt) {
            output.push('<');
            rest = after_start;
            continue;
        }
        if webvtt {
            // Keep the base text. Only discard an annotation once it closes,
            // so an unfinished <rt> cannot hide the rest of the cue. WebVTT
            // allows </ruby> to close the final <rt> implicitly.
            // https://www.w3.org/TR/webvtt1/#webvtt-cue-ruby-span
            let start = match candidate.split('.').next() {
                Some("ruby") => {
                    ruby.push(None);
                    None
                }
                Some("rt") => {
                    if let Some(offset) = ruby.last_mut() {
                        *offset = Some(output.len());
                    }
                    None
                }
                Some("/rt") => ruby.last_mut().and_then(Option::take),
                Some("/ruby") => ruby.pop().flatten(),
                _ => None,
            };
            if let Some(start) = start {
                output.truncate(start);
            }
        }
        rest = &after_start[end + 1..];
    }
    push_text(output, rest);
}

fn is_transcript_tag(value: &str, webvtt: bool) -> bool {
    let value = value.trim_start_matches('/');
    // SubRip also accepts uppercase emphasis tags. Match the whole tag
    // so comparisons like `A < B > C` survive.
    if !webvtt && matches!(value, "B" | "I" | "U" | "s" | "S") {
        return true;
    }
    // SubRip uses font tags for text styling and allows HTML-like attributes.
    // Match the complete tag name so literal text such as `<font-size>` stays.
    if !webvtt
        && value
            .split_ascii_whitespace()
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("font"))
    {
        return true;
    }
    let name = value
        .split(|ch: char| ch.is_whitespace() || ch == '.' || ch == ':')
        .next()
        .unwrap_or_default();
    matches!(name, "b" | "c" | "i" | "lang" | "ruby" | "rt" | "u" | "v")
        // Only WebVTT has timestamps inside cue text.
        // https://www.w3.org/TR/webvtt1/#webvtt-cue-timestamp
        || (webvtt
            && value.contains(':')
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b':' | b'.')))
}

fn preflight_zip(bytes: &[u8]) -> Result<()> {
    preflight_zip_with_limits(
        bytes,
        MAX_ARCHIVE_ENTRIES,
        MAX_ARCHIVE_ENTRY_BYTES,
        MAX_ARCHIVE_EXPANDED_BYTES,
    )
}

fn preflight_zip_with_limits(
    bytes: &[u8],
    max_entries: usize,
    max_entry_bytes: u64,
    max_expanded_bytes: u64,
) -> Result<()> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).context("open Office ZIP container")?;
    if archive.len() > max_entries {
        bail!(
            "Office archive has {} entries; maximum is {max_entries}",
            archive.len()
        );
    }
    let mut expanded = 0_u64;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        if entry.size() > max_entry_bytes {
            let name = entry.name().map_or_else(
                |_| "<invalid entry name>".to_owned(),
                |name| name.into_owned(),
            );
            bail!(
                "Office archive entry {name:?} expands to {} bytes; per-entry maximum is {max_entry_bytes}",
                entry.size(),
            );
        }
        expanded = expanded
            .checked_add(entry.size())
            .ok_or_else(|| anyhow!("Office archive expanded-size overflow"))?;
        if expanded > max_expanded_bytes {
            bail!("Office archive expands past the {max_expanded_bytes}-byte maximum");
        }
    }
    Ok(())
}

fn read_zip_entry<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
) -> Result<Option<String>> {
    let Ok(mut entry) = archive.by_name(name) else {
        return Ok(None);
    };
    if !entry.is_file() || entry.size() > MAX_ARCHIVE_ENTRY_BYTES {
        bail!("unsafe or oversized Office archive entry {name:?}");
    }
    let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
    entry
        .by_ref()
        .take(MAX_ARCHIVE_ENTRY_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_ARCHIVE_ENTRY_BYTES {
        bail!("Office archive entry {name:?} exceeded its extraction limit");
    }
    Ok(Some(String::from_utf8(bytes).with_context(|| {
        format!("Office XML {name:?} is not UTF-8")
    })?))
}

fn is_markup_compatibility(reader: &NsReader<&[u8]>, name: QName<'_>) -> Result<bool> {
    let (ResolveResult::Bound(namespace), _) = reader.resolver().resolve_element(name) else {
        return Ok(false);
    };
    let uri = quick_xml::escape::unescape(namespace.as_ref())
        .context("decode Office markup compatibility namespace")?;
    Ok(uri == "http://schemas.openxmlformats.org/markup-compatibility/2006")
}

fn is_word_namespace(namespace: ResolveResult<'_>) -> Result<bool> {
    let ResolveResult::Bound(namespace) = namespace else {
        return Ok(false);
    };
    let uri = quick_xml::escape::unescape(namespace.as_ref())
        .context("decode WordprocessingML namespace")?;
    Ok(matches!(
        uri.as_ref(),
        "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            | "http://purl.oclc.org/ooxml/wordprocessingml/main"
    ))
}

/// A row starts with zero omitted columns and a cell occupies one column by
/// default. Limit the extra separators Word can request in either case.
/// https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.gridbefore
/// https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.gridspan
fn docx_grid_width(
    reader: &NsReader<&[u8]>,
    tag: &quick_xml::events::BytesStart<'_>,
    default: u32,
) -> Result<u32> {
    for attribute in tag.attributes() {
        let attribute = attribute.context("parse Word grid width")?;
        let (namespace, name) = reader.resolver().resolve_attribute(attribute.key);
        if name.as_ref() == "val" && is_word_namespace(namespace)? {
            let value = attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0)?;
            if let Ok(width) = value.trim().parse::<u32>()
                && (default..=default + MAX_OFFICE_OMITTED_COLUMNS).contains(&width)
            {
                return Ok(width);
            }
        }
    }
    Ok(default)
}

fn xml_text(xml: &str) -> Result<String> {
    xml_text_part(xml, false)
}

fn xml_text_part(xml: &str, skip_slide_numbers: bool) -> Result<String> {
    let mut reader = NsReader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut output = String::new();
    let mut text_depth = 0_usize;
    let mut skipped_depth = 0_usize;
    // A text box can appear twice, as a modern drawing and its legacy fallback.
    // Keep the first branch with text in each (possibly nested) block. A
    // picture or paragraph separators alone must not hide a readable fallback.
    let mut alternatives = Vec::new();
    let mut last_text_end = 0;
    // A nested table must not overwrite its enclosing cell's span.
    let mut cells = Vec::new();
    let mut starts_with_table = None;
    loop {
        let before = output.len();
        let event = reader.read_event().context("parse Office XML")?;
        match event {
            Event::Start(_) if skipped_depth > 0 => skipped_depth += 1,
            Event::End(_) if skipped_depth > 0 => skipped_depth -= 1,
            Event::Start(tag)
                if tag.local_name().as_ref() == "AlternateContent"
                    && is_markup_compatibility(&reader, tag.name())? =>
            {
                alternatives.push(output.len());
            }
            Event::End(tag)
                if tag.local_name().as_ref() == "AlternateContent"
                    && is_markup_compatibility(&reader, tag.name())? =>
            {
                alternatives.pop();
            }
            Event::Start(ref tag) | Event::Empty(ref tag)
                if skipped_depth == 0
                    && matches!(tag.local_name().as_ref(), "Choice" | "Fallback")
                    && is_markup_compatibility(&reader, tag.name())? =>
            {
                if let Some(&start) = alternatives.last() {
                    if last_text_end <= start {
                        output.truncate(start);
                    } else if matches!(event, Event::Start(_)) {
                        skipped_depth = 1;
                    }
                }
            }
            // Word puts the pronunciation in w:rt before the text in w:rubyBase.
            // Including both can split a single word across several readings.
            // https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.ruby
            // Tracked row and cell property changes carry the old grid widths.
            Event::Start(tag)
                if matches!(
                    tag.local_name().as_ref(),
                    "rt" | "tcPrChange" | "trPrChange"
                ) && is_word_namespace(reader.resolver().resolve_element(tag.name()).0)? =>
            {
                skipped_depth = 1;
            }
            // These tab lists define paragraph layout, not tab characters:
            // https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.tabs
            // https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.drawing.tabstoplist
            // A moved source is a revision; its destination carries the text.
            // https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.movefromrun
            Event::Start(tag)
                if matches!(
                    tag.local_name().as_ref(),
                    "del" | "delText" | "moveFrom" | "instrText" | "tabs" | "tabLst"
                ) =>
            {
                skipped_depth = 1;
            }
            Event::Start(tag)
                if skip_slide_numbers
                    && tag.local_name().as_ref() == "fld"
                    && is_slide_number_field(&reader, &tag)? =>
            {
                skipped_depth = 1;
            }
            Event::Start(tag) if tag.local_name().as_ref() == "t" => text_depth += 1,
            Event::End(tag) if tag.local_name().as_ref() == "t" => {
                text_depth = text_depth.saturating_sub(1);
            }
            Event::Text(text) if text_depth > 0 => {
                push_bounded(&mut output, &text.xml10_content())?
            }
            Event::CData(text) if text_depth > 0 => {
                push_bounded(&mut output, &text.xml10_content())?
            }
            Event::GeneralRef(reference) if text_depth > 0 => {
                push_bounded(&mut output, &xml_reference(&reference)?)?;
            }
            // DrawingML breaks can contain run properties; empty WordprocessingML
            // breaks and tabs may also use paired start/end tags. A `w:cr` is a
            // line break, like `w:br`, rather than a new paragraph.
            // https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.drawing.break
            // https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.carriagereturn
            Event::Start(ref tag) | Event::Empty(ref tag) if skipped_depth == 0 => {
                match tag.local_name().as_ref() {
                    "tc" => {
                        starts_with_table.get_or_insert_with(|| output.trim().is_empty());
                        if matches!(event, Event::Empty(_)) {
                            push_bounded(&mut output, "\t")?;
                        } else {
                            cells.push((output.len(), 1));
                        }
                    }
                    "gridBefore"
                        if is_word_namespace(reader.resolver().resolve_element(tag.name()).0)? =>
                    {
                        for _ in 0..docx_grid_width(&reader, tag, 0)? {
                            push_bounded(&mut output, "\t")?;
                        }
                    }
                    "gridSpan"
                        if is_word_namespace(reader.resolver().resolve_element(tag.name()).0)? =>
                    {
                        if let Some((_, width)) = cells.last_mut() {
                            *width = docx_grid_width(&reader, tag, 1)?;
                        }
                    }
                    "br" | "cr" => push_bounded(&mut output, "\n")?,
                    // A Word positional tab advances the text even without a tab stop.
                    // https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.positionaltab
                    "tab" | "ptab" => push_bounded(&mut output, "\t")?,
                    // Word can encode a visible hyphen outside its text nodes.
                    // https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.wordprocessing.nobreakhyphen
                    "noBreakHyphen" => push_bounded(&mut output, "\u{2011}")?,
                    _ => {}
                }
            }
            Event::End(tag) if skipped_depth == 0 => match tag.local_name().as_ref() {
                "p" | "tr" => push_bounded(&mut output, "\n")?,
                "tc" => {
                    // An empty <p></p> emits a newline that <p/> does not.
                    // Left in a blank cell, it makes normalize_text trim the
                    // preceding tab and shifts the next value one column left.
                    let (start, width) = cells.pop().unwrap_or((output.len(), 1));
                    if output
                        .get(start..)
                        .is_some_and(|cell| cell.trim().is_empty())
                    {
                        output.truncate(start);
                    }
                    for _ in 0..width {
                        push_bounded(&mut output, "\t")?;
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
        if !alternatives.is_empty() && output.len() > before && !output[before..].trim().is_empty()
        {
            last_text_end = output.len();
        }
    }
    Ok(normalize_text(&output, starts_with_table.unwrap_or(false)))
}

fn is_slide_number_field(
    reader: &NsReader<&[u8]>,
    tag: &quick_xml::events::BytesStart<'_>,
) -> Result<bool> {
    let (ResolveResult::Bound(namespace), _) = reader.resolver().resolve_element(tag.name()) else {
        return Ok(false);
    };
    let uri =
        quick_xml::escape::unescape(namespace.as_ref()).context("decode DrawingML namespace")?;
    if !matches!(
        uri.as_ref(),
        "http://schemas.openxmlformats.org/drawingml/2006/main"
            | "http://purl.oclc.org/ooxml/drawingml/main"
    ) {
        return Ok(false);
    }
    let Some(kind) = tag.try_get_attribute("type")? else {
        return Ok(false);
    };
    Ok(kind.normalized_value(quick_xml::XmlVersion::Implicit1_0)? == "slidenum")
}

fn xml_reference(reference: &quick_xml::events::BytesRef<'_>) -> Result<String> {
    Ok(match reference.as_ref() {
        "amp" => "&".to_owned(),
        "lt" => "<".to_owned(),
        "gt" => ">".to_owned(),
        "quot" => "\"".to_owned(),
        "apos" => "'".to_owned(),
        _ => reference
            .resolve_char_ref()?
            .map(|ch| ch.to_string())
            .ok_or_else(|| anyhow!("Office XML contains an unsupported entity"))?,
    })
}

fn push_bounded(output: &mut String, value: &str) -> Result<()> {
    push_bounded_with_limit(output, value, MAX_WORKING_TEXT_BYTES)
}

fn push_bounded_with_limit(output: &mut String, value: &str, limit: usize) -> Result<()> {
    if output.len().saturating_add(value.len()) > limit {
        bail!("extracted document text exceeds the {limit}-byte working limit");
    }
    output.push_str(value);
    Ok(())
}

fn normalize_text(text: &str, preserve_leading_tabs: bool) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut output = String::with_capacity(normalized.len());
    let mut blank = 0;
    for line in normalized.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        output.push_str(line);
        output.push('\n');
    }
    // Leading tabs may stand for empty cells in the first row.
    output
        .trim_end()
        .trim_start_matches(|ch: char| ch.is_whitespace() && !(preserve_leading_tabs && ch == '\t'))
        .to_owned()
}

fn one_line(text: &str, max_chars: usize) -> String {
    one_line_chars(text.chars(), max_chars)
}

fn one_line_chars(chars: impl Iterator<Item = char>, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut output = String::new();
    let mut pending_space = false;
    let mut emitted = 0_usize;
    for ch in chars {
        if emitted == max_chars {
            break;
        }
        if ch.is_whitespace() {
            pending_space = !output.is_empty();
            continue;
        }
        if pending_space {
            output.push(' ');
            emitted += 1;
            pending_space = false;
            if emitted == max_chars {
                break;
            }
        }
        output.push(ch);
        emitted += 1;
        if emitted == max_chars {
            break;
        }
    }
    output
}

fn slugify(value: &str) -> String {
    let mut output = String::new();
    let mut dash = false;
    for ch in value.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            output.push(ch);
            dash = false;
        } else if !dash {
            output.push('-');
            dash = true;
        }
    }
    let output = output.trim_matches('-');
    if output.is_empty() {
        "document".to_owned()
    } else {
        output.to_owned()
    }
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn key_namespace() -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        b"https://github.com/akitaonrails/ai-memory/companions/ai-memory-importer/document",
    )
}

fn document_key(format: DocumentFormat, sha256: &str) -> String {
    Uuid::new_v5(
        &key_namespace(),
        format!("{}:{sha256}", format.as_str()).as_bytes(),
    )
    .to_string()
}

fn provenance_marker(key: &str) -> String {
    format!("<!-- ai-memory-document-import:{key} -->")
}

const IMPORT_NOTICE: &str = "> Imported from an untrusted local document by ai-memory-importer.";

/// Whether a stored page looks like an import of `plan`'s source file. It only
/// picks the wording of a refusal: anyone can write these lines, so they never
/// authorize replacing the page or counting it as imported.
fn is_import_of_same_file(stored: &str, plan: &DocumentPlan) -> bool {
    let digest = format!("- SHA-256: `{}`", plan.source_sha256);
    stored.lines().any(|line| line == IMPORT_NOTICE)
        && stored.lines().any(|line| line == digest)
        && stored
            .trim_end()
            .ends_with(&provenance_marker(&plan.import_key))
}

fn render_page(
    title: &str,
    source_filename: &str,
    format: DocumentFormat,
    sha256: &str,
    extracted: &str,
    key: &str,
) -> String {
    format!(
        "# {title}\n\n{IMPORT_NOTICE}\n\n- Source file: `{}`\n- Format: `{}`\n- SHA-256: `{sha256}`\n- Extractor: `{IMPORT_VERSION}`\n\n## Extracted content\n\n{extracted}\n\n{}",
        source_filename.replace('`', "'"),
        format.as_str(),
        provenance_marker(key)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentmemory::mock::{MockServer, StoredVersion};
    use lopdf::content::{Content, Operation};
    use lopdf::{Document, Object, Stream, dictionary};
    use std::fs::File;
    use std::io::Write;
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;

    const NO_DATES: &XlsxDates = &XlsxDates::NONE;

    fn write_zip(path: &Path, entries: &[(&str, &str)]) {
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        for (name, body) in entries {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    fn write_pdf(path: &Path, text: &str) {
        write_pdf_pages(path, &[text]);
    }

    fn write_pdf_pages(path: &Path, pages: &[&str]) {
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Courier",
        });
        let resources_id = document.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let mut kids = Vec::with_capacity(pages.len());
        for text in pages {
            let content = Content {
                operations: vec![
                    Operation::new("BT", vec![]),
                    Operation::new("Tf", vec!["F1".into(), 12.into()]),
                    Operation::new("Td", vec![72.into(), 720.into()]),
                    Operation::new("Tj", vec![Object::string_literal(*text)]),
                    Operation::new("ET", vec![]),
                ],
            };
            let content_id = document.add_object(Stream::new(
                dictionary! {},
                content.encode().expect("encode PDF content"),
            ));
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "Contents" => content_id,
            });
            kids.push(page_id.into());
        }
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => i64::try_from(pages.len()).expect("page count fits i64"),
                "Resources" => resources_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        document.save(path).expect("write PDF fixture");
    }

    fn write_xlsx(path: &Path) {
        write_zip(
            path,
            &[
                (
                    "[Content_Types].xml",
                    r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/></Types>"#,
                ),
                (
                    "_rels/.rels",
                    r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
                ),
                (
                    "xl/workbook.xml",
                    r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Totals" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#,
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="s"><v>0</v></c>
      <c r="B1" t="inlineStr"><is><r><t>大</t></r><r><t>阪</t></r><rPh sb="0" eb="2"><t>オオサカ</t></rPh></is></c>
    </row>
    <row r="1048576"><c r="A1048576" t="s"><v>1</v></c><c r="XFD1048576"><v>42</v></c></row>
  </sheetData>
</worksheet>"#,
                ),
                (
                    "xl/sharedStrings.xml",
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <si><t>東京</t><rPh sb="0" eb="2"><t>トウキョウ</t></rPh></si>
  <si><t>Item</t></si>
</sst>"#,
                ),
            ],
        );
    }

    fn apply_args(file: &Path, server_url: &str, manifest: &Path) -> DocumentArgs {
        DocumentArgs {
            file: file.to_path_buf(),
            workspace: Some("w".into()),
            project: Some("p".into()),
            dest_prefix: DEFAULT_DEST_PREFIX.into(),
            title: None,
            server_url: server_url.into(),
            auth: Default::default(),
            apply: true,
            manifest_out: Some(manifest.to_path_buf()),
            create_destination: false,
            show_body: false,
        }
    }

    #[test]
    fn text_plan_is_redacted_bounded_attributed_and_deterministic() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("Release Notes.md");
        fs::write(
            &file,
            format!(
                "# Release\n\ntoken=abcdefghijklmnop\n{}",
                "x".repeat(MAX_EXTRACTED_BYTES)
            ),
        )
        .unwrap();
        let first = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        let second = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert_eq!(first.destination_path, second.destination_path);
        assert_eq!(first.import_key, second.import_key);
        assert!(
            first
                .destination_path
                .starts_with("imported/documents/release-notes-")
        );
        assert!(first.body.contains("token=[REDACTED]"));
        assert!(!first.body.contains("abcdefghijklmnop"));
        assert!(first.body.contains("Source file: `Release Notes.md`"));
        assert!(first.body.contains("SHA-256:"));
        assert!(
            first
                .body
                .trim_end()
                .ends_with(&provenance_marker(&first.import_key))
        );
        assert!(first.truncated);
        assert!(first.body.contains("Document truncated"));
        let titled = plan_document(
            &file,
            "w",
            "p",
            DEFAULT_DEST_PREFIX,
            Some("token=abcdefghijklmnop"),
        )
        .unwrap();
        assert_eq!(titled.title, "token=[REDACTED]");
    }

    #[test]
    fn destination_path_redacts_file_name_credentials_before_cutting() {
        let temp = TempDir::new().unwrap();
        let token = concat!("sk-", "1234567890abcdefghijklmnop"); // split for secret scanners
        let short = format!("notes-{token}.md");
        let cut = format!("{}-{token}.md", "x".repeat(54));
        for (filename, leak) in [
            (short.as_str(), "sk-123"),
            (cut.as_str(), "sk-123"),
            ("token=abcdefghijklmnop.txt", "abcdefghijklmnop"),
        ] {
            let file = temp.path().join(filename);
            fs::write(&file, "Ordinary body.\n").unwrap();
            let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
            assert!(
                !plan.destination_path.contains(leak),
                "{filename}: {}",
                plan.destination_path
            );
            assert!(!plan.body.contains(leak), "{filename}: {}", plan.body);
        }

        // Control: an ordinary file name keeps the exact same slug.
        let file = temp.path().join("Release Notes.md");
        fs::write(&file, "Ordinary body.\n").unwrap();
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        let sha = &plan.source_sha256;
        assert_eq!(
            plan.destination_path,
            format!("imported/documents/release-notes-{sha}.md")
        );
    }

    #[test]
    fn markdown_plan_preserves_code_blocks_and_hard_line_breaks() {
        let temp = TempDir::new().unwrap();
        let content = "    # Indented code\n\nfirst line  \nsecond line\n\n```text\nA\n\n\nB\n```";
        for name in ["guide.md", "guide.MARKDOWN"] {
            let file = temp.path().join(name);
            fs::write(&file, format!("{content}\n").replace('\n', "\r\n")).unwrap();
            let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
            assert!(
                plan.body
                    .contains(&format!("## Extracted content\n\n{content}\n\n")),
                "{name}: {:?}",
                plan.body
            );
            assert_eq!(plan.extracted_bytes, content.len());
        }
    }

    #[test]
    fn delimited_text_keeps_empty_cells_and_whitespace_in_quoted_fields() {
        let temp = TempDir::new().unwrap();
        for (filename, source, expected) in [
            (
                "quarters.TSV",
                "\u{feff}\tQ1\tQ2\r\nRevenue\t17\t\r\n\t\t\r\n\t\t\r\n",
                "\tQ1\tQ2\nRevenue\t17\t\n\t\t\n\t\t",
            ),
            (
                "notes.csv",
                "name,notes\r\nA,\"line one  \r\n\r\n\r\nline four\"\r\n",
                "name,notes\nA,\"line one  \n\n\nline four\"",
            ),
        ] {
            let file = temp.path().join(filename);
            fs::write(&file, source).unwrap();
            let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
            assert_eq!(plan.format, DocumentFormat::Text);
            assert!(
                plan.body
                    .contains(&format!("## Extracted content\n\n{expected}\n\n")),
                "{filename}: {:?}",
                plan.body
            );
            assert_eq!(plan.extracted_bytes, expected.len());
        }
    }

    #[test]
    fn text_plan_drops_a_leading_utf8_bom() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("notes.md");
        fs::write(&file, "\u{feff}# Overview\n\nBody line.\n").unwrap();
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(
            !plan.body.contains('\u{feff}'),
            "BOM reached the page body: {:?}",
            plan.body
        );
        assert!(
            plan.body.contains("## Extracted content\n\n# Overview\n"),
            "{:?}",
            plan.body
        );
    }

    #[test]
    fn docx_alternate_content_keeps_one_copy_per_text_box() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("boxes.docx");
        let text_box = r#"<mc:AlternateContent>
            <mc:Choice Requires="wps"><w:drawing><wps:txbx><w:txbxContent>
                <w:p><w:r><w:t>Order &amp; delivery</w:t></w:r></w:p>
            </w:txbxContent></wps:txbx></w:drawing></mc:Choice>
            <mc:Fallback><w:pict><v:textbox><w:txbxContent>
                <w:p><w:r><w:t>Order &amp; delivery</w:t></w:r></w:p>
            </w:txbxContent></v:textbox></w:pict></mc:Fallback>
        </mc:AlternateContent>"#;
        let xml = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"
                xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"
                xmlns:v="urn:schemas-microsoft-com:vml">
                <w:body><w:p><w:r>{text_box}{text_box}</w:r></w:p></w:body>
            </w:document>"#
        );
        write_zip(&file, &[("word/document.xml", &xml)]);
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert_eq!(plan.body.matches("Order & delivery").count(), 2);
    }

    #[test]
    fn office_alternate_content_prefers_the_first_branch_with_text() {
        let xml = r#"<p:sp xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
                xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
                xmlns:m="http://schemas.openxmlformats.org/markup-compatibility/200&#54;">
            <m:AlternateContent>
                <m:Choice Requires="p"><p:pic/></m:Choice>
                <m:Fallback><a:p><a:r><a:t>Caption</a:t></a:r></a:p></m:Fallback>
            </m:AlternateContent>
            <m:AlternateContent>
                <m:Choice Requires="p"><a:p><a:r><a:t>Label</a:t></a:r></a:p></m:Choice>
                <m:Choice Requires="a"><a:p><a:r><a:t>Other</a:t></a:r></a:p></m:Choice>
                <m:Fallback><a:p><a:r><a:t>Old</a:t></a:r></a:p></m:Fallback>
            </m:AlternateContent>
            <a:p><a:r><a:t>Label</a:t></a:r></a:p>
        </p:sp>"#;
        assert_eq!(xml_text(xml).unwrap(), "Caption\nLabel\nLabel");
        let unrelated = xml.replace("markup-compatibility", "custom");
        assert_eq!(
            xml_text(&unrelated).unwrap(),
            "Caption\nLabel\nOther\nOld\nLabel"
        );
    }

    #[test]
    fn office_empty_fallback_drops_picture_only_paragraph_separators() {
        for fallback in ["<mc:Fallback></mc:Fallback>", "<mc:Fallback/>"] {
            let xml = format!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                    xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">
                    <w:p><w:r><w:t>Before</w:t></w:r></w:p>
                    <mc:AlternateContent>
                        <mc:Choice Requires="w"><w:p><w:r><w:drawing/></w:r></w:p></mc:Choice>
                        {fallback}
                    </mc:AlternateContent>
                    <w:p><w:r><w:t>After</w:t></w:r></w:p>
                </w:document>"#
            );
            assert_eq!(xml_text(&xml).unwrap(), "Before\nAfter", "{fallback}");
        }
    }

    #[test]
    fn office_alternate_content_selects_nested_branches_independently() {
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">
            <mc:AlternateContent>
                <mc:Choice Requires="w">
                    <w:p><w:r><w:t>Outer</w:t></w:r></w:p>
                    <mc:AlternateContent>
                        <mc:Choice Requires="w">
                            <w:p><w:del><w:r><w:delText>Gone</w:delText></w:r></w:del></w:p>
                        </mc:Choice>
                        <mc:Fallback><w:p><w:r><w:t>Inner</w:t></w:r></w:p></mc:Fallback>
                    </mc:AlternateContent>
                </mc:Choice>
                <mc:Fallback><w:p><w:r><w:t>Old</w:t></w:r></w:p></mc:Fallback>
            </mc:AlternateContent>
        </w:document>"#;
        assert_eq!(xml_text(xml).unwrap(), "Outer\nInner");
    }

    #[test]
    fn docx_keeps_words_together_across_phonetic_guides() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("station.docx");
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:body><w:p>
                <w:r><w:ruby>
                    <w:rt><w:r><w:t>とう</w:t></w:r></w:rt>
                    <w:rubyBase><w:r><w:t>東</w:t></w:r></w:rubyBase>
                </w:ruby></w:r>
                <w:r><w:ruby>
                    <w:rt><w:r><w:t>きょう</w:t></w:r></w:rt>
                    <w:rubyBase><w:r><w:t>京</w:t></w:r></w:rubyBase>
                </w:ruby></w:r>
                <w:r><w:t>駅</w:t></w:r>
            </w:p></w:body>
        </w:document>"#;
        write_zip(&file, &[("word/document.xml", xml)]);
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(
            plan.body.contains("## Extracted content\n\n東京駅\n"),
            "{}",
            plan.body
        );
    }

    #[test]
    fn docx_recognizes_strict_ruby_by_namespace() {
        let xml = r#"<x:p xmlns:x="http://purl.oclc.org/ooxml/wordprocessingml/main" xmlns:y="urn:other">
            <x:r><x:ruby>
                <x:rt><x:r><x:t>to</x:t><x:br/><x:t>u</x:t></x:r></x:rt>
                <x:rubyBase><x:r><x:t>東</x:t></x:r></x:rubyBase>
            </x:ruby></x:r>
            <y:rt><x:r><x:t> &amp; other text</x:t></x:r></y:rt>
        </x:p>"#;
        assert_eq!(xml_text(xml).unwrap(), "東 & other text");
    }

    #[test]
    fn docx_keeps_move_destination_without_duplicating_source() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("moved.docx");
        write_zip(
            &file,
            &[(
                "word/document.xml",
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:moveToRangeStart w:author="Fixture" w:date="2026-11-13T12:00:00Z" w:id="0" w:name="move1"/><w:moveTo w:id="1" w:author="Fixture"><w:r><w:t xml:space="preserve">MOVED TEXT. </w:t></w:r></w:moveTo><w:moveToRangeEnd w:id="0"/><w:r><w:t xml:space="preserve">KEPT TEXT. </w:t></w:r><w:moveFromRangeStart w:author="Fixture" w:date="2026-11-13T12:00:00Z" w:id="2" w:name="move1"/><w:moveFrom w:id="3" w:author="Fixture"><w:r><w:t>MOVED TEXT.</w:t><w:br/></w:r><w:ins w:id="4" w:author="Fixture"><w:r><w:t>OLD SOURCE.</w:t></w:r></w:ins></w:moveFrom><w:moveFromRangeEnd w:id="2"/></w:p></w:body></w:document>"#,
            )],
        );
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(
            plan.body
                .contains("## Extracted content\n\nMOVED TEXT. KEPT TEXT.\n"),
            "{}",
            plan.body
        );
        assert_eq!(plan.body.matches("MOVED TEXT.").count(), 1);
        assert!(!plan.body.contains("OLD SOURCE."));
    }

    #[test]
    fn docx_move_filter_keeps_insertions_and_ordinary_text() {
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t xml:space="preserve">moveFrom is a revision element. </w:t></w:r><w:ins w:id="1" w:author="Fixture"><w:r><w:t>INSERTED TEXT.</w:t></w:r></w:ins><w:del w:id="2" w:author="Fixture"><w:r><w:delText>DELETED TEXT.</w:delText></w:r></w:del></w:p></w:body></w:document>"#;
        assert_eq!(
            xml_text(xml).unwrap(),
            "moveFrom is a revision element. INSERTED TEXT."
        );
    }

    #[test]
    fn docx_extracts_document_footnote_text_and_decodes_entities() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("brief.docx");
        write_zip(
            &file,
            &[
                (
                    "word/document.xml",
                    r#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>Hello &amp; world</w:t></w:r><w:del><w:r><w:delText>deleted secret</w:delText></w:r></w:del><w:instrText>field instruction</w:instrText></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>"#,
                ),
                (
                    "word/footnotes.xml",
                    r#"<w:footnotes xmlns:w="w"><w:footnote><w:p><w:r><w:t>Foot</w:t></w:r></w:p></w:footnote></w:footnotes>"#,
                ),
            ],
        );
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(plan.body.contains("Hello & world"), "{}", plan.body);
        assert!(plan.body.contains("A\n\tB"), "{}", plan.body);
        assert!(plan.body.contains("## Footnotes"));
        assert!(plan.body.contains("Foot"));
        assert!(!plan.body.contains("deleted secret"));
        assert!(!plan.body.contains("field instruction"));
    }

    #[test]
    fn docx_preserves_nonbreaking_hyphen_elements() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("hyphen.docx");
        for hyphen in ["<w:noBreakHyphen/>", "<w:noBreakHyphen></w:noBreakHyphen>"] {
            let document = format!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Profit</w:t>{hyphen}<w:t>loss</w:t></w:r></w:p></w:body></w:document>"#
            );
            write_zip(&file, &[("word/document.xml", &document)]);
            let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
            assert!(
                plan.body
                    .contains("## Extracted content\n\nProfit\u{2011}loss\n"),
                "{hyphen}: {}",
                plan.body
            );
        }
    }

    #[test]
    fn docx_nonbreaking_hyphens_keep_literal_text_and_skipped_runs_unchanged() {
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Profit‑loss</w:t></w:r></w:p><w:p><w:r><w:t>Kept</w:t></w:r><w:del><w:r><w:delText>deleted</w:delText><w:noBreakHyphen/></w:r></w:del><w:instrText>field instruction</w:instrText><w:r><w:t> together</w:t></w:r></w:p></w:body></w:document>"#;
        assert_eq!(xml_text(xml).unwrap(), "Profit\u{2011}loss\nKept together");
    }

    #[test]
    fn docx_keeps_leading_empty_cells_when_the_table_starts_the_document() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("owners.docx");
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:body><w:p></w:p><w:tbl>
                <w:tr><w:tc/><w:tc><w:p/></w:tc><w:tc><w:p><w:r><w:t>Owner</w:t></w:r></w:p></w:tc></w:tr>
                <w:tr><w:tc/><w:tc><w:p/></w:tc><w:tc><w:p><w:r><w:t>Pat</w:t></w:r></w:p></w:tc></w:tr>
            </w:tbl></w:body>
        </w:document>"#;
        let blank = xml.replace("Owner", "").replace("Pat", "");
        write_zip(&file, &[("word/document.xml", &blank)]);
        let error = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("document contained no extractable text")
        );

        write_zip(&file, &[("word/document.xml", xml)]);
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(
            plan.body
                .contains("## Extracted content\n\n\t\tOwner\n\n\t\tPat\n"),
            "{}",
            plan.body
        );
    }

    #[test]
    fn pptx_keeps_leading_empty_cells_when_the_table_starts_the_slide() {
        let xml = r#"<a:tbl xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
            <a:tr h="1000"><a:tc/><a:tc><a:txBody><a:p><a:r><a:t>Owner</a:t></a:r></a:p></a:txBody></a:tc></a:tr>
        </a:tbl>"#;
        assert_eq!(xml_text(xml).unwrap(), "\tOwner");
    }

    #[test]
    fn a_later_table_does_not_change_leading_paragraph_whitespace() {
        let xml = r#"<w:body xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:p><w:r><w:tab/><w:t>Intro</w:t></w:r></w:p>
            <w:tbl><w:tr><w:tc/><w:tc><w:p><w:r><w:t>Owner</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
        </w:body>"#;
        assert_eq!(xml_text(xml).unwrap(), "Intro\n\tOwner");
    }

    #[test]
    fn docx_table_keeps_empty_cells_in_their_columns() {
        for empty in ["<w:p/>", "<w:p></w:p>", "<w:p><w:pPr/></w:p>"] {
            let document = format!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
                    <w:body><w:p><w:r><w:t>Price list</w:t></w:r></w:p>
                    <w:tbl>
                      <w:tr>
                        <w:tc>{empty}</w:tc><w:tc>{empty}</w:tc>
                        <w:tc><w:p><w:r><w:t>Owner</w:t></w:r></w:p></w:tc>
                      </w:tr>
                      <w:tr>
                        <w:tc><w:p><w:r><w:t>Widget</w:t></w:r></w:p></w:tc>
                        <w:tc>{empty}</w:tc>
                        <w:tc><w:p><w:r><w:t>Pat</w:t></w:r></w:p></w:tc>
                      </w:tr>
                    </w:tbl></w:body>
                </w:document>"#
            );
            assert_eq!(
                xml_text(&document).unwrap(),
                "Price list\n\t\tOwner\n\nWidget\n\t\tPat",
                "{empty}"
            );
        }
    }

    #[test]
    fn docx_omitted_leading_cells_keep_the_first_value_in_its_column() {
        let xml = r#"<w:tbl xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:tr><w:trPr><w:gridBefore w:val="2"/></w:trPr>
                <w:tc><w:p><w:r><w:t>Ada</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc/><w:tc/><w:tc><w:p><w:r><w:t>Ben</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:trPr><w:gridBefore w:val="1"></w:gridBefore></w:trPr>
                <w:tc/><w:tc><w:p><w:r><w:t>Cal</w:t></w:r></w:p></w:tc></w:tr>
        </w:tbl>"#;
        assert_eq!(xml_text(xml).unwrap(), "\t\tAda\n\n\t\tBen\n\n\t\tCal");
    }

    #[test]
    fn docx_grid_before_uses_only_the_current_bounded_word_value() {
        for (gap, tabs) in [("32", 32), ("33", 0), ("0", 0), ("invalid", 0)] {
            let xml = format!(
                r#"<x:tr xmlns:x="http://purl.oclc.org/ooxml/wordprocessingml/main" xmlns:z="urn:other">
                    <x:trPr>
                        <x:gridBefore z:val="7" x:val="{gap}"/>
                        <z:gridBefore x:val="6"/>
                        <x:trPrChange><x:trPr><x:gridBefore x:val="5"/></x:trPr></x:trPrChange>
                    </x:trPr>
                    <x:tc><x:p><x:r><x:t>Pat</x:t></x:r></x:p></x:tc>
                </x:tr>"#
            );
            assert_eq!(xml_text(&xml).unwrap(), format!("{}Pat", "\t".repeat(tabs)));
        }
    }

    #[test]
    fn docx_merged_cells_keep_the_next_value_in_its_column() {
        let xml = r#"<w:tbl xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p/></w:tc>
                <w:tc><w:p><w:r><w:t>Ada</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"></w:gridSpan></w:tcPr>
                <w:p><w:r><w:t>Overnight</w:t></w:r></w:p></w:tc>
                <w:tc><w:p><w:r><w:t>Ben</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc/><w:tc/><w:tc><w:p><w:r><w:t>Cal</w:t></w:r></w:p></w:tc></w:tr>
        </w:tbl>"#;
        assert_eq!(
            xml_text(xml).unwrap(),
            "\t\tAda\n\nOvernight\n\t\tBen\n\n\t\tCal"
        );
    }

    #[test]
    fn a_nested_table_keeps_its_enclosing_docx_cell_span() {
        let xml = r#"<w:tr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr>
                <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p/>
            </w:tc><w:tc><w:p><w:r><w:t>Outer</w:t></w:r></w:p></w:tc>
        </w:tr>"#;
        assert_eq!(xml_text(xml).unwrap(), "Inner\n\n\t\tOuter");
    }

    #[test]
    fn docx_grid_span_uses_only_the_current_bounded_word_value() {
        for (span, tabs) in [
            ("3", 3),
            ("33", 33),
            ("34", 1),
            ("0", 1),
            ("invalid", 1),
            ("4294967295", 1),
        ] {
            let xml = format!(
                r#"<x:tr xmlns:x="http://purl.oclc.org/ooxml/wordprocessingml/main" xmlns:z="urn:other">
                    <x:tc><x:tcPr>
                        <x:gridSpan z:val="7" x:val="{span}"/>
                        <z:gridSpan x:val="6"/>
                        <x:tcPrChange><x:tcPr><x:gridSpan x:val="5"/></x:tcPr></x:tcPrChange>
                    </x:tcPr><x:p></x:p></x:tc>
                    <x:tc><x:p><x:r><x:t>Pat</x:t></x:r></x:p></x:tc>
                </x:tr>"#
            );
            assert_eq!(xml_text(&xml).unwrap(), format!("{}Pat", "\t".repeat(tabs)));
        }
    }

    #[test]
    fn pptx_table_keeps_breaks_and_paragraphs_inside_a_cell() {
        for empty in [
            "<a:tc/>",
            "<a:tc></a:tc>",
            "<a:tc><a:txBody><a:p/></a:txBody><a:tcPr/></a:tc>",
            "<a:tc><a:txBody><a:p></a:p></a:txBody><a:tcPr/></a:tc>",
        ] {
            let table = format!(
                r#"<a:tbl xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
                    <a:tr h="1000">
                      <a:tc><a:txBody><a:p><a:r><a:t>First</a:t></a:r><a:br/><a:r><a:t>line</a:t></a:r></a:p>
                        <a:p><a:r><a:t>Second</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc>
                      {empty}
                      <a:tc><a:txBody><a:p><a:r><a:t>Pat</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc>
                    </a:tr></a:tbl>"#
            );
            assert_eq!(
                xml_text(&table).unwrap(),
                "First\nline\nSecond\n\t\tPat",
                "{empty}"
            );
        }
    }

    #[test]
    fn docx_run_separators_are_preserved_and_sanitized() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("separators.docx");
        for line_break in ["<w:br/>", "<w:br></w:br>", "<w:cr/>", "<w:cr></w:cr>"] {
            for tab in [
                "<w:tab/>",
                "<w:tab></w:tab>",
                r#"<w:ptab w:alignment="right" w:relativeTo="margin" w:leader="none"/>"#,
                r#"<w:ptab w:alignment="right" w:relativeTo="margin" w:leader="none"></w:ptab>"#,
            ] {
                let document = format!(
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>First line</w:t>{line_break}<w:t>Host</w:t>{tab}<w:t>8443 token=abcdefghijklmnop</w:t></w:r></w:p><w:p><w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/><w:tab w:val="left" w:pos="1440"></w:tab></w:tabs></w:pPr><w:r><w:t>Kept</w:t></w:r><w:del><w:r><w:delText>DELETED_SENTINEL</w:delText>{line_break}{tab}</w:r></w:del><w:r><w:instrText>FIELD_SENTINEL</w:instrText><w:t> together</w:t></w:r></w:p></w:body></w:document>"#
                );
                write_zip(&file, &[("word/document.xml", &document)]);
                let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
                assert!(
                    plan.body
                        .contains("First line\nHost\t8443 token=[REDACTED]\nKept together"),
                    "break {line_break}, tab {tab}: {}",
                    plan.body
                );
                assert!(!plan.body.contains("abcdefghijklmnop"));
                assert!(!plan.body.contains("DELETED_SENTINEL"));
                assert!(!plan.body.contains("FIELD_SENTINEL"));
            }
        }
    }

    #[test]
    fn pdf_extracts_text_by_page() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("brief.pdf");
        write_pdf(&file, "Quarterly result");
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(plan.body.contains("## Page 1"), "{}", plan.body);
        assert!(plan.body.contains("Quarterly result"), "{}", plan.body);
    }

    #[test]
    fn pdf_without_text_reports_the_ocr_hint() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("blank.pdf");
        for payload in ["", "  ", "\x01\x07"] {
            write_pdf(&file, payload);
            let error = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap_err();
            assert!(
                error.to_string().contains("image-only PDFs need OCR"),
                "payload {payload:?}: {error:#}"
            );
        }

        let mixed = temp.path().join("mixed.pdf");
        write_pdf_pages(&mixed, &["  ", "Second page text"]);
        let plan = plan_document(&mixed, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        let page_one = plan.body.find("## Page 1").unwrap();
        let page_two = plan.body.find("## Page 2\n\nSecond page text").unwrap();
        assert!(page_one < page_two, "{}", plan.body);
    }

    #[test]
    fn docx_without_extractable_text_fails_closed_even_with_separator_footnotes() {
        let temp = TempDir::new().unwrap();
        let image_only = temp.path().join("scan.docx");
        let separator_footnotes = r#"<w:footnotes xmlns:w="w"><w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote></w:footnotes>"#;
        let separator_endnotes = r#"<w:endnotes xmlns:w="w"><w:endnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:endnote></w:endnotes>"#;
        write_zip(
            &image_only,
            &[
                (
                    "word/document.xml",
                    r#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:drawing/></w:r></w:p></w:body></w:document>"#,
                ),
                ("word/footnotes.xml", separator_footnotes),
                ("word/endnotes.xml", separator_endnotes),
            ],
        );
        let error = plan_document(&image_only, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("document contained no extractable text"),
            "{error:#}"
        );

        let with_notes = temp.path().join("notes.docx");
        write_zip(
            &with_notes,
            &[
                (
                    "word/document.xml",
                    r#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>Body text</w:t></w:r></w:p></w:body></w:document>"#,
                ),
                ("word/footnotes.xml", separator_footnotes),
                (
                    "word/endnotes.xml",
                    r#"<w:endnotes xmlns:w="w"><w:endnote w:id="1"><w:p><w:r><w:t>Citation</w:t></w:r></w:p></w:endnote></w:endnotes>"#,
                ),
            ],
        );
        let plan = plan_document(&with_notes, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(plan.body.contains("Body text"), "{}", plan.body);
        assert!(!plan.body.contains("## Footnotes"), "{}", plan.body);
        assert!(
            plan.body.contains("## Endnotes\n\nCitation"),
            "{}",
            plan.body
        );
    }

    #[test]
    fn pptx_generated_slide_number_alone_is_not_extractable_text() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("number.pptx");
        for (field, expected) in [
            (r#"<d:fld type="slidenum"><d:t>1</d:t></d:fld>"#, None),
            ("<d:r><d:t>1</d:t></d:r>", Some("1")),
            (
                r#"<d:fld type="datetime1"><d:t>2026</d:t></d:fld>"#,
                Some("2026"),
            ),
        ] {
            let slide = format!(
                r#"<p:sld xmlns:p="p" xmlns:d="http://purl.oclc.org/ooxml/drawingml/main">
                    <p:pic/><d:p>{field}</d:p>
                </p:sld>"#
            );
            write_zip(
                &file,
                &[
                    (
                        "ppt/presentation.xml",
                        r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#,
                    ),
                    (
                        "ppt/_rels/presentation.xml.rels",
                        r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#,
                    ),
                    ("ppt/slides/slide1.xml", &slide),
                ],
            );
            let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None);
            if let Some(expected) = expected {
                assert!(plan.unwrap().body.lines().any(|line| line == expected));
            } else {
                assert!(
                    plan.unwrap_err()
                        .to_string()
                        .contains("no extractable text")
                );
            }
        }
    }

    #[test]
    fn pptx_without_extractable_text_fails_closed_and_mixed_slides_keep_numbering() {
        let temp = TempDir::new().unwrap();
        let empty_deck = temp.path().join("scan.pptx");
        write_zip(
            &empty_deck,
            &[
                (
                    "ppt/presentation.xml",
                    r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#,
                ),
                (
                    "ppt/_rels/presentation.xml.rels",
                    r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#,
                ),
                (
                    "ppt/slides/slide1.xml",
                    "<p:sld xmlns:p=\"p\"><p:cSld><p:spTree/></p:cSld></p:sld>",
                ),
                (
                    "ppt/slides/_rels/slide1.xml.rels",
                    r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide1.xml"/></Relationships>"#,
                ),
                (
                    "ppt/notesSlides/notesSlide1.xml",
                    "<p:notes xmlns:p=\"p\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\">\
                     <p><t>\u{0001}   </t></p>\
                     <p><a:fld type=\"slidenum\"><a:t>3</a:t></a:fld></p></p:notes>",
                ),
            ],
        );
        let error = plan_document(&empty_deck, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("document contained no extractable text"),
            "{error:#}"
        );

        let mixed_deck = temp.path().join("mixed.pptx");
        write_zip(
            &mixed_deck,
            &[
                (
                    "ppt/presentation.xml",
                    r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/><p:sldId id="257" r:id="rId2"/></p:sldIdLst></p:presentation>"#,
                ),
                (
                    "ppt/_rels/presentation.xml.rels",
                    r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/></Relationships>"#,
                ),
                (
                    "ppt/slides/slide1.xml",
                    "<p:sld xmlns:p=\"p\"><p:cSld><p:spTree/></p:cSld></p:sld>",
                ),
                (
                    "ppt/slides/slide2.xml",
                    "<p:sld xmlns:p=\"p\"><p><t>Second slide fact</t></p></p:sld>",
                ),
            ],
        );
        let plan = plan_document(&mixed_deck, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        let slide_one = plan.body.find("## Slide 1").unwrap();
        let slide_two = plan.body.find("## Slide 2\n\nSecond slide fact").unwrap();
        assert!(slide_one < slide_two, "{}", plan.body);
    }

    #[test]
    fn xlsx_without_extractable_cells_fails_closed_and_mixed_sheets_keep_order() {
        let temp = TempDir::new().unwrap();
        let empty_book = temp.path().join("empty.xlsx");
        let workbook = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Summary" sheetId="1" r:id="rId1"/><sheet name="Totals" sheetId="2" r:id="rId2"/></sheets></workbook>"#;
        let relationships = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#;
        write_zip(
            &empty_book,
            &[
                ("xl/workbook.xml", workbook),
                ("xl/_rels/workbook.xml.rels", relationships),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData/></worksheet>"#,
                ),
                (
                    "xl/worksheets/sheet2.xml",
                    "<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData><row r=\"1\"><c r=\"A1\"/><c r=\"B1\" t=\"inlineStr\"><is><t>\u{0001}   </t></is></c></row></sheetData></worksheet>",
                ),
            ],
        );
        let error = plan_document(&empty_book, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("document contained no extractable text"),
            "{error:#}"
        );

        let mixed_book = temp.path().join("mixed.xlsx");
        write_zip(
            &mixed_book,
            &[
                ("xl/workbook.xml", workbook),
                ("xl/_rels/workbook.xml.rels", relationships),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData/></worksheet>"#,
                ),
                (
                    "xl/worksheets/sheet2.xml",
                    r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Revenue</t></is></c><c r="B1"><v>42</v></c></row></sheetData></worksheet>"#,
                ),
            ],
        );
        let plan = plan_document(&mixed_book, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        let summary = plan.body.find("## Sheet: Summary").unwrap();
        let totals = plan.body.find("## Sheet: Totals").unwrap();
        assert!(summary < totals, "{}", plan.body);
        assert!(plan.body.contains("Revenue\t42"), "{}", plan.body);
    }

    #[test]
    fn pdf_refuses_content_stream_expansion_past_limit() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("large-stream.pdf");
        write_pdf(&file, &"x".repeat(4_096));
        let bytes = fs::read(file).unwrap();
        assert!(extract_pdf_inner_with_limit(&bytes, 64).is_err());
    }

    #[test]
    fn xlsx_reads_the_open_xml_sdk_worksheet_name() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("workbook.xlsx");
        for target in ["/xl/worksheets/sheet.xml", "worksheets/sheet.xml"] {
            let relationships = format!(
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="{target}"/></Relationships>"#
            );
            write_zip(
                &file,
                &[
                    (
                        "[Content_Types].xml",
                        r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
                    ),
                    (
                        "_rels/.rels",
                        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
                    ),
                    (
                        "xl/workbook.xml",
                        r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets><sheet xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" name="Totals" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
                    ),
                    ("xl/_rels/workbook.xml.rels", &relationships),
                    (
                        "xl/worksheets/sheet.xml",
                        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>42</v></c></row></sheetData></worksheet>"#,
                    ),
                ],
            );
            let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
            assert!(
                plan.body.contains("## Sheet: Totals\n\n    42"),
                "{}",
                plan.body
            );
        }
        assert!(xlsx_sheet_target("worksheets/../sheet.xml").is_err());
        assert!(xlsx_sheet_target("https://example.invalid/xl/worksheets/sheet.xml").is_err());
    }

    #[test]
    fn xlsx_extracts_sheet_names_and_cells_without_phonetic_hints() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("totals.xlsx");
        write_xlsx(&file);
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(plan.body.contains("## Sheet: Totals"), "{}", plan.body);
        assert!(plan.body.contains("    東京\t大阪\n"), "{}", plan.body);
        assert!(!plan.body.contains("トウキョウ"));
        assert!(!plan.body.contains("オオサカ"));
        assert!(plan.body.contains("Item\t42"), "{}", plan.body);
        assert!(
            !plan.body.contains("Item\t\t"),
            "a jump from A to XFD must not expand the empty rectangle: {}",
            plan.body
        );
    }

    #[test]
    fn xlsx_decodes_carriage_returns_once_per_text_run() {
        for (runs, expected) in [
            ("<t>São_x000D_\nPaulo</t>", "São Paulo"),
            ("<t>A_x000d_B&#x5F;x000D_C</t>", "A B C"),
            ("<t>_x005F_x000D_</t>", "_x000D_"),
            ("<t>_x005f_x005F_x000D_</t>", "_x005F_x000D_"),
            ("<t>_x005F_x123G_ _x1234_</t>", "_x005F_x123G_ _x1234_"),
            ("<r><t>A_x00</t></r><r><t>0D_B</t></r>", "A_x000D_B"),
            ("<t>_x000D_</t>", ""),
        ] {
            let shared = xlsx_shared_strings(&format!("<sst><si>{runs}</si></sst>")).unwrap();
            let sheet = format!(
                r#"<worksheet><sheetData><row><c t="s"><v>0</v></c><c t="inlineStr"><is>{runs}</is></c></row></sheetData></worksheet>"#
            );
            let mut output = String::new();
            let has_text =
                extract_xlsx_sheet(&sheet, &shared, NO_DATES, &mut 0, &mut output).unwrap();
            assert_eq!(output, format!("    {expected}\t{expected}\n"), "{runs}");
            assert_eq!(has_text, !expected.is_empty(), "{runs}");
        }
    }

    #[test]
    fn xlsx_decodes_cached_formula_strings_once() {
        for (formula, cached, expected) in [
            (r#""A"&amp;CHAR(13)&amp;"B""#, "A_x000D_B", "A B"),
            (r#""_x"&amp;"000D_""#, "_x005F_x000D_", "_x000D_"),
            ("CHAR(13)", "&#x5F;x000D_", ""),
        ] {
            let sheet = format!(
                r#"<worksheet><sheetData><row><c t="str"><f>{formula}</f><v>{cached}</v></c></row></sheetData></worksheet>"#
            );
            let mut output = String::new();
            let has_text = extract_xlsx_sheet(&sheet, &[], NO_DATES, &mut 0, &mut output).unwrap();
            assert_eq!(output, format!("    {expected}\n"), "{cached}");
            assert_eq!(has_text, !expected.is_empty(), "{cached}");
        }
    }

    #[test]
    fn xlsx_keeps_omitted_blank_cells_in_their_columns() {
        let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetData>
            <row r="1">
              <c r="A1" t="inlineStr"><is><t>Item</t></is></c>
              <c r="B1" t="inlineStr"><is><t>Cost</t></is></c>
              <c r="C1" t="inlineStr"><is><t>Owner</t></is></c>
            </row>
            <row r="2">
              <c r="A2" t="inlineStr"><is><t>Widget</t></is></c>
              <c r="C2" t="inlineStr"><is><t>Pat</t></is></c>
            </row>
            <row r="3">
              <c r="B3"><v>44</v></c>
              <c r="C3" t="inlineStr"><is><t>Chris</t></is></c>
            </row>
            <row r="4">
              <c r="A4" t="inlineStr"><is><t>Near</t></is></c>
              <c r="AZ4" t="inlineStr"><is><t>Far</t></is></c>
            </row>
          </sheetData>
        </worksheet>"#;
        let mut output = String::new();
        extract_xlsx_sheet(sheet, &[], NO_DATES, &mut 0, &mut output).unwrap();
        assert_eq!(
            output,
            "    Item\tCost\tOwner\n    Widget\t\tPat\n    \t44\tChris\n    Near\tFar\n"
        );
    }

    #[test]
    fn xlsx_boolean_cells_read_as_true_and_false() {
        let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetData>
            <row r="1">
              <c r="A1" t="b"><v>1</v></c>
              <c r="B1" t="b"><f>A1=2</f><v>0</v></c>
              <c r="C1"><v>1</v></c>
              <c r="D1" t="b"/>
              <c r="E1"><v>0</v></c>
            </row>
          </sheetData>
        </worksheet>"#;
        let mut output = String::new();
        extract_xlsx_sheet(sheet, &[], NO_DATES, &mut 0, &mut output).unwrap();
        assert_eq!(output, "    TRUE\tFALSE\t1\t\t0\n");
    }

    #[test]
    fn xlsx_date_cells_read_as_iso_dates() {
        let workbook = r#"<workbook><workbookPr/></workbook>"#;
        // The first `xf` is not a cell style; cells count from `cellXfs`.
        let styles = r#"<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <numFmts count="2">
            <numFmt numFmtId="164" formatCode="dd/mm/yyyy\ hh:mm"/>
            <numFmt numFmtId="165" formatCode="0.0\ &quot;days&quot;"/>
          </numFmts>
          <cellStyleXfs count="1"><xf numFmtId="14"/></cellStyleXfs>
          <cellXfs count="4">
            <xf numFmtId="0"/>
            <xf numFmtId="14" applyNumberFormat="1"><alignment horizontal="left"/></xf>
            <xf numFmtId="164"/>
            <xf numFmtId="165"/>
          </cellXfs>
        </styleSheet>"#;
        let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
          <sheetData>
            <row r="1">
              <c r="A1" s="1"><v>46381</v></c>
              <c r="B1" s="2" t="n"><f>A1+0.5</f><v>46381.5</v></c>
              <c r="C1" s="3"><v>46381</v></c>
              <c r="D1" s="0"><v>46381</v></c>
              <c r="E1"><v>46381</v></c>
              <c r="F1" s="1"/>
              <c r="G1" s="1" t="str"><v>46381</v></c>
              <c r="H1" s="1" t="s"><v>0</v></c>
              <c r="I1" s="1" t="b"><v>1</v></c>
            </row>
          </sheetData>
        </worksheet>"#;
        let dates = XlsxDates::parse(workbook, Some(styles));
        let mut output = String::new();
        extract_xlsx_sheet(sheet, &["tbd".into()], &dates, &mut 0, &mut output).unwrap();
        assert_eq!(
            output,
            "    2026-12-25\t2026-12-25 12:00:00\t46381\t46381\t46381\t\t46381\ttbd\tTRUE\n"
        );
    }

    #[test]
    fn malformed_styles_leave_dates_as_numbers() {
        let styles = r#"<styleSheet><cellXfs><xf numFmtId="14"/></fonts></styleSheet>"#;
        let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" s="0"><v>46381</v></c></row></sheetData></worksheet>"#;
        let dates = XlsxDates::parse("<workbook/>", Some(styles));
        let mut output = String::new();
        extract_xlsx_sheet(sheet, &[], &dates, &mut 0, &mut output).unwrap();
        assert_eq!(output, "    46381\n");
    }

    #[test]
    fn xlsx_explicit_and_omitted_empty_rows_preserve_spacing() {
        for empty_row in [r#"<row r="2"></row>"#, r#"<row r="2"/>"#, ""] {
            let sheet = format!(
                r#"<worksheet><sheetData>
                    <row r="1"><c r="A1"><v>10</v></c></row>
                    {empty_row}
                    <row r="3"><c r="A3"><v>30</v></c></row>
                </sheetData></worksheet>"#
            );
            let mut cells = 0;
            let mut output = String::new();
            assert!(extract_xlsx_sheet(&sheet, &[], NO_DATES, &mut cells, &mut output).unwrap());
            assert_eq!(output, "    10\n    \n    30\n", "{empty_row}");
            assert_eq!(cells, 2, "{empty_row}");
        }
    }

    #[test]
    fn xlsx_gaps_around_explicit_empty_rows_do_not_add_more_separators() {
        for empty_row in [r#"<row r="3"></row>"#, r#"<row r="3"/>"#] {
            let sheet = format!(
                r#"<worksheet><sheetData>
                    <row r="1"><c><v>1</v></c></row>
                    {empty_row}
                    <row r="5"><c><v>5</v></c></row>
                </sheetData></worksheet>"#
            );
            let mut output = String::new();
            extract_xlsx_sheet(&sheet, &[], NO_DATES, &mut 0, &mut output).unwrap();
            assert_eq!(output, "    1\n    \n    5\n");
        }
    }

    #[test]
    fn xlsx_row_gaps_use_one_bounded_separator_between_rows() {
        let sheet = r#"<worksheet><sheetData>
            <row r="7"><c><v>7</v></c></row>
            <row><c><v>8</v></c></row>
            <row r="9"><c><v>9</v></c></row>
            <row r="1048576"><c><v>End</v></c></row>
        </sheetData></worksheet>"#;
        let mut output = String::new();
        let mut cells = 0;
        extract_xlsx_sheet(sheet, &[], NO_DATES, &mut cells, &mut output).unwrap();
        assert_eq!(output, "    7\n    8\n    9\n    \n    End\n");
        assert_eq!(cells, 4);

        let mut cells = 0;
        let limit = "    7\n    8\n    9\n".len();
        let error = extract_xlsx_sheet_with_limit(
            sheet,
            &[],
            NO_DATES,
            &mut cells,
            &mut String::new(),
            limit,
        )
        .unwrap_err();
        assert!(error.to_string().contains("18-byte working limit"));
        assert_eq!(cells, 3);
    }

    #[test]
    fn xlsx_explicit_empty_row_respects_nesting_and_output_limit() {
        for empty_row in ["<row></row>", "<row/>"] {
            let nested =
                format!("<worksheet><sheetData><row>{empty_row}</row></sheetData></worksheet>");
            assert!(
                extract_xlsx_sheet(&nested, &[], NO_DATES, &mut 0, &mut String::new())
                    .unwrap_err()
                    .to_string()
                    .contains("nested XLSX row"),
                "{empty_row}"
            );

            let sheet = format!("<worksheet><sheetData>{empty_row}</sheetData></worksheet>");
            assert!(
                extract_xlsx_sheet_with_limit(&sheet, &[], NO_DATES, &mut 0, &mut String::new(), 4)
                    .unwrap_err()
                    .to_string()
                    .contains("4-byte working limit"),
                "{empty_row}"
            );
        }
    }

    #[test]
    fn xlsx_column_index_reads_a1_references() {
        assert_eq!(xlsx_column_index("A1"), Some(0));
        assert_eq!(xlsx_column_index("C2"), Some(2));
        assert_eq!(xlsx_column_index("AA10"), Some(26));
        assert_eq!(xlsx_column_index("XFD1048576"), Some(16_383));
        assert_eq!(xlsx_column_index("42"), None);
    }

    #[test]
    fn xlsx_keeps_explicit_cells_aligned_after_implicit_columns() {
        let sheet = r#"<worksheet><sheetData>
            <row><c><v>1</v></c><c r="C1"><v>3</v></c></row>
            <row><c/><c><v>2</v></c><c r="C2"><v>3</v></c></row>
            <row><c r="B3"><v>2</v></c><c/><c r="D3"><v>4</v></c></row>
            <row><c r="AZ4"><v>1</v></c><c><v>2</v></c><c r="BC4"><v>4</v></c></row>
        </sheetData></worksheet>"#;
        let mut output = String::new();
        extract_xlsx_sheet(sheet, &[], NO_DATES, &mut 0, &mut output).unwrap();
        assert_eq!(
            output,
            "    1\t\t3\n    \t2\t3\n    \t2\t\t4\n    1\t2\t\t4\n"
        );
    }

    #[test]
    fn xlsx_empty_shared_string_cells_keep_their_columns() {
        for empty in [
            r#"<c t="s"/>"#,
            r#"<c t="s"></c>"#,
            r#"<c t="s"><v/></c>"#,
            r#"<c t="s"><v></v></c>"#,
        ] {
            let sheet = format!(
                r#"<worksheet><sheetData><row><c><v>7</v></c>{empty}<c t="s"><v>0</v></c></row></sheetData></worksheet>"#
            );
            let mut output = String::new();
            let mut cells = 0;
            let shared = ["Last".to_owned()];
            assert!(
                extract_xlsx_sheet(&sheet, &shared, NO_DATES, &mut cells, &mut output).unwrap()
            );
            assert_eq!(output, "    7\t\tLast\n", "{empty}");
            assert_eq!(cells, 3);

            let blank = format!("<worksheet><sheetData><row>{empty}</row></sheetData></worksheet>");
            assert!(
                !extract_xlsx_sheet(&blank, &shared, NO_DATES, &mut 0, &mut String::new()).unwrap()
            );
        }
    }

    #[test]
    fn xlsx_nonempty_shared_string_indexes_still_require_a_table_entry() {
        for (index, reason) in [("bad", "non-numeric index"), ("1", "out of range")] {
            let sheet = format!(
                r#"<worksheet><sheetData><row><c t="s"><v>{index}</v></c></row></sheetData></worksheet>"#
            );
            let error = extract_xlsx_sheet(
                &sheet,
                &["First".into()],
                NO_DATES,
                &mut 0,
                &mut String::new(),
            )
            .unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
        }
    }

    #[test]
    fn xlsx_empty_shared_strings_preserve_cell_indexes() {
        for empty in ["<si/>", "<si></si>", "<si><t/></si>"] {
            let shared_xml = format!("<sst>{empty}<si><t>Label</t></si><si><t>Last</t></si></sst>");
            let shared = xlsx_shared_strings(&shared_xml).unwrap();
            let sheet = r#"<worksheet><sheetData><row><c t="s"><v>0</v></c><c t="s"><v>1</v></c><c t="s"><v>2</v></c></row></sheetData></worksheet>"#;
            let mut output = String::new();
            let mut cells = 0;
            extract_xlsx_sheet(sheet, &shared, NO_DATES, &mut cells, &mut output).unwrap();
            assert_eq!(output, "    \tLabel\tLast\n", "{empty}");
            assert_eq!(cells, 3);
        }
    }

    #[test]
    fn xlsx_cells_cut_at_the_cell_limit_are_redacted_first() {
        let key = "Ab3".repeat(1_500);
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{key}\n-----END PRIVATE KEY-----");
        let token = concat!("sk-", "1234567890abcdefghijklmnop"); // split for secret scanners
        let cut = format!("{} {token}", "x".repeat(MAX_XLSX_CELL_CHARS - 10));
        for content in [pem, cut] {
            let shared = format!(
                r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>{content}</t></si></sst>"#
            );
            let inline = format!(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>{content}</t></is></c></row></sheetData></worksheet>"#
            );
            let mut output = xlsx_shared_strings(&shared).unwrap().join("\n");
            extract_xlsx_sheet(&inline, &[], NO_DATES, &mut 0, &mut output).unwrap();
            assert!(!output.contains("Ab3Ab3"), "{output}");
            assert!(!output.contains("sk-123"), "{output}");
        }
        // Control: a cell under the limit is kept as written; the
        // document-wide pass redacts it later.
        let short = r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>plain  cell</t></si></sst>"#;
        assert_eq!(xlsx_shared_strings(short).unwrap(), ["plain cell"]);
    }

    #[test]
    fn xlsx_sheet_names_cut_at_the_heading_limit_are_redacted_first() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("workbook.xlsx");
        let token = concat!("sk-", "1234567890abcdefghijklmnop"); // split for secret scanners
        let cut = format!("{} {token}", "x".repeat(110));
        for (name, kept) in [(cut.as_str(), None), ("Totals", Some("## Sheet: Totals\n"))] {
            let workbook = format!(
                r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets><sheet xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" name="{name}" sheetId="1" r:id="rId1"/></sheets></workbook>"#
            );
            write_zip(
                &file,
                &[
                    (
                        "[Content_Types].xml",
                        r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
                    ),
                    (
                        "_rels/.rels",
                        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
                    ),
                    ("xl/workbook.xml", &workbook),
                    (
                        "xl/_rels/workbook.xml.rels",
                        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet.xml"/></Relationships>"#,
                    ),
                    (
                        "xl/worksheets/sheet.xml",
                        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>42</v></c></row></sheetData></worksheet>"#,
                    ),
                ],
            );
            let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
            assert!(!plan.body.contains("sk-123"), "{}", plan.body);
            if let Some(kept) = kept {
                assert!(plan.body.contains(kept), "{}", plan.body);
            }
        }
    }

    #[test]
    fn xlsx_keeps_shared_string_limits_and_validates_phonetic_xml() {
        let entries = "<si/>".repeat(MAX_SHARED_STRINGS);
        let at_limit = format!("<sst>{entries}</sst>");
        assert_eq!(
            xlsx_shared_strings(&at_limit).unwrap().len(),
            MAX_SHARED_STRINGS
        );
        let over_limit = format!("<sst>{entries}<si/></sst>");
        let error = xlsx_shared_strings(&over_limit).unwrap_err();
        assert!(error.to_string().contains("shared-string limit"), "{error}");

        for xml in [
            "<sst><si><si/></si></sst>",
            r#"<sst><si><t>東京</t><rPh sb="0" eb="2"><si/></rPh></si></sst>"#,
        ] {
            let error = xlsx_shared_strings(xml).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("nested XLSX shared string entry"),
                "{error}"
            );
        }

        let shared =
            r#"<sst><si><t>東京</t><rPh sb="0" eb="2"><t>&undeclared;</t></rPh></si></sst>"#;
        let error = xlsx_shared_strings(shared).unwrap_err();
        assert!(error.to_string().contains("unsupported entity"), "{error}");

        let sheet = r#"<worksheet><sheetData><row><c t="inlineStr"><is><t>大阪</t><rPh sb="0" eb="2"><t>&undeclared;</t></rPh></is></c></row></sheetData></worksheet>"#;
        let error =
            extract_xlsx_sheet(sheet, &[], NO_DATES, &mut 0, &mut String::new()).unwrap_err();
        assert!(error.to_string().contains("unsupported entity"), "{error}");
    }

    #[test]
    fn xlsx_sheet_order_skips_a_chartsheet_and_keeps_the_worksheets() {
        let workbook = r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Chart1" sheetId="2" r:id="rId2"/></sheets></workbook>"#;
        let relationships = r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartsheet" Target="chartsheets/sheet1.xml"/></Relationships>"#;
        let sheets = xlsx_sheet_order(workbook, relationships).unwrap();
        assert_eq!(
            sheets,
            vec![("Data".to_owned(), "xl/worksheets/sheet1.xml".to_owned())]
        );
    }

    #[test]
    fn xlsx_sheet_order_still_reports_a_workbook_of_only_chartsheets() {
        let workbook = r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Chart1" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let relationships = r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartsheet" Target="chartsheets/sheet1.xml"/></Relationships>"#;
        let error = xlsx_sheet_order(workbook, relationships).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("XLSX workbook contains no worksheets"),
            "{error}"
        );
    }

    #[test]
    fn xlsx_row_hits_output_limit_before_parsing_later_cells() {
        let xml = r#"<worksheet><sheetData><row><c t="s"><v>0</v></c><c/><c><v>&invalid;</v></c></row></sheetData></worksheet>"#;
        let mut output = String::new();
        let mut cells = 0;
        let error = extract_xlsx_sheet_with_limit(
            xml,
            &["A".to_owned()],
            NO_DATES,
            &mut cells,
            &mut output,
            5,
        )
        .unwrap_err();
        assert!(error.to_string().contains("5-byte working limit"));
        assert_eq!(output, "    A");
        assert_eq!(cells, 2);
    }

    #[test]
    fn xlsx_normalizes_a_long_shared_string_once_before_repeated_references() {
        let shared_xml = format!("<sst><si><t>{}</t></si></sst>", "x".repeat(1_500_000));
        let shared = xlsx_shared_strings(&shared_xml).unwrap();
        assert_eq!(shared[0].len(), 4_096);

        let cells_xml = (0..100)
            .map(|_| r#"<c t="s"><v>0</v></c>"#)
            .collect::<String>();
        let sheet = format!("<worksheet><sheetData><row>{cells_xml}</row></sheetData></worksheet>");
        let mut output = String::new();
        let mut cells = 0;
        let error = extract_xlsx_sheet_with_limit(
            &sheet,
            &shared,
            NO_DATES,
            &mut cells,
            &mut output,
            9_000,
        )
        .unwrap_err();
        assert!(error.to_string().contains("9000-byte working limit"));
        assert_eq!(cells, 3);
        assert_eq!(output.len(), 8_198);
    }

    #[test]
    fn one_line_stops_consuming_when_its_character_budget_is_full() {
        let consumed = std::cell::Cell::new(0_usize);
        let chars = std::iter::from_fn(|| {
            let next = consumed.get() + 1;
            consumed.set(next);
            assert!(next <= 4_096, "one_line consumed past its output budget");
            Some('x')
        });
        let output = one_line_chars(chars, 4_096);
        assert_eq!(output.len(), 4_096);
        assert_eq!(consumed.get(), 4_096);
    }

    #[test]
    fn pptx_uses_presentation_order_and_includes_speaker_notes() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("deck.pptx");
        write_zip(
            &file,
            &[
                (
                    "ppt/presentation.xml",
                    r#"<p:presentation
                        xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
                        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                        xmlns:sections="http://schemas.microsoft.com/office/powerpoint/2010/main">
                      <p:sldIdLst>
                        <p:sldId id="256" r:id="rId10"/>
                        <p:sldId id="257" r:id="rId2"/>
                      </p:sldIdLst>
                      <p:extLst>
                        <p:ext uri="{521415D9-36F7-43E2-AB2F-B90AF26B5E84}">
                          <sections:sectionLst>
                            <sections:section name="Overview" id="{11111111-2222-3333-4444-555555555555}">
                              <sections:sldIdLst>
                                <sections:sldId id="256"/>
                                <sections:sldId id="257"/>
                              </sections:sldIdLst>
                            </sections:section>
                          </sections:sectionLst>
                        </p:ext>
                      </p:extLst>
                    </p:presentation>"#,
                ),
                (
                    "ppt/_rels/presentation.xml.rels",
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/><Relationship Id="rId10" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide10.xml"/></Relationships>"#,
                ),
                (
                    "ppt/slides/slide10.xml",
                    r#"<p:sld xmlns:p="p" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
                       <a:p><a:r><a:t>Ten</a:t></a:r></a:p>
                       <a:p><a:fld type="slidenum"><a:t>10</a:t></a:fld></a:p>
                    </p:sld>"#,
                ),
                (
                    "ppt/slides/slide2.xml",
                    "<p:sld xmlns:p=\"p\"><p><t>Two</t></p></p:sld>",
                ),
                (
                    "ppt/slides/_rels/slide2.xml.rels",
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide7.xml"/></Relationships>"#,
                ),
                (
                    "ppt/notesSlides/notesSlide7.xml",
                    r#"<p:notes xmlns:p="p" xmlns:d="http://purl.oclc.org/ooxml/drawingml/main">
                       <d:p><d:r><d:t>Say this</d:t></d:r></d:p>
                       <d:p><d:r><d:t>7</d:t></d:r></d:p>
                       <d:p><d:fld type="slidenum"><d:t>3</d:t></d:fld></d:p>
                    </p:notes>"#,
                ),
            ],
        );
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        let ten = plan.body.find("Ten").unwrap();
        let two = plan.body.find("Two").unwrap();
        assert!(ten < two);
        assert!(plan.body.contains("## Slide 1"));
        assert!(plan.body.contains("## Slide 2"));
        assert!(plan.body.contains("## Slide 1\n\nTen\n10"), "{}", plan.body);
        assert!(
            plan.body.contains("### Speaker notes\n\nSay this\n7"),
            "{}",
            plan.body
        );
        assert!(!plan.body.lines().any(|line| line == "3"), "{}", plan.body);
    }

    #[test]
    fn pptx_reads_open_xml_sdk_slide_and_notes_part_names() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("sdk.pptx");
        write_zip(
            &file,
            &[
                (
                    "ppt/presentation.xml",
                    r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst></p:presentation>"#,
                ),
                (
                    "ppt/_rels/presentation.xml.rels",
                    r#"<Relationships><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="/ppt/slides/slide.xml"/></Relationships>"#,
                ),
                (
                    "ppt/slides/slide.xml",
                    r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Release plan</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#,
                ),
                (
                    "ppt/slides/_rels/slide.xml.rels",
                    r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide.xml"/></Relationships>"#,
                ),
                (
                    "ppt/notesSlides/notesSlide.xml",
                    r#"<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Confirm the testing owner.</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#,
                ),
            ],
        );
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(
            plan.body.contains(
                "## Slide 1\n\nRelease plan\n\n### Speaker notes\n\nConfirm the testing owner."
            ),
            "{}",
            plan.body
        );
    }

    #[test]
    fn pptx_strict_slide_ids_keep_requiring_relationship_ids() {
        let presentation = r#"<presentation
          xmlns="http://purl.oclc.org/ooxml/presentationml/main"
          xmlns:link="http://purl.oclc.org/ooxml/officeDocument/relationships">
          <sldIdLst><sldId id="256" link:id="rId1"/></sldIdLst>
        </presentation>"#;
        let relationships = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
          <Relationship Id="rId1" Type="http://purl.oclc.org/ooxml/officeDocument/relationships/slide" Target="slides/slide1.xml"/>
        </Relationships>"#;
        assert_eq!(
            pptx_slide_order(presentation, relationships).unwrap(),
            ["ppt/slides/slide1.xml"]
        );
        let missing = presentation.replace(r#" link:id="rId1""#, "");
        assert_eq!(
            pptx_slide_order(&missing, relationships)
                .unwrap_err()
                .to_string(),
            "missing PPTX slide id"
        );
    }

    #[test]
    fn pptx_run_separators_are_preserved_and_sanitized() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("separators.pptx");
        let tab_stops = r#"<a:tab pos="914400" algn="l"/><a:tab pos="1828800" algn="l"></a:tab>"#;
        let list_style = format!(
            "<a:lstStyle><a:defPPr><a:tabLst>{tab_stops}</a:tabLst></a:defPPr><a:lvl1pPr><a:tabLst>{tab_stops}</a:tabLst></a:lvl1pPr></a:lstStyle>"
        );
        // The first shape makes any injected tab in the next shape's paragraph
        // properties visible instead of letting normalize_text trim it away.
        let first_shape = "<p:sp><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Heading</a:t></a:r></a:p></p:txBody></p:sp>";
        for line_break in [
            "<a:br/>",
            "<a:br></a:br>",
            r#"<a:br><a:rPr lang="en-US"/></a:br>"#,
        ] {
            let slide = format!(
                r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree>{first_shape}<p:sp><p:txBody><a:bodyPr/>{list_style}<a:p><a:pPr><a:tabLst>{tab_stops}</a:tabLst></a:pPr><a:r><a:t>Use</a:t></a:r>{line_break}<a:r><a:t>TLS token=abcdefghijklmnop</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            );
            let notes = format!(
                r#"<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree>{first_shape}<p:sp><p:txBody><a:bodyPr/>{list_style}<a:p><a:pPr><a:tabLst>{tab_stops}</a:tabLst></a:pPr><a:r><a:t>Say</a:t></a:r>{line_break}<a:r><a:t>this token=abcdefghijklmnop</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#
            );
            write_zip(
                &file,
                &[
                    (
                        "ppt/presentation.xml",
                        r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#,
                    ),
                    (
                        "ppt/_rels/presentation.xml.rels",
                        r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#,
                    ),
                    ("ppt/slides/slide1.xml", &slide),
                    (
                        "ppt/slides/_rels/slide1.xml.rels",
                        r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide1.xml"/></Relationships>"#,
                    ),
                    ("ppt/notesSlides/notesSlide1.xml", &notes),
                ],
            );
            let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
            assert!(
                plan.body
                    .contains("## Slide 1\n\nHeading\nUse\nTLS token=[REDACTED]"),
                "break {line_break}: {}",
                plan.body
            );
            assert!(
                plan.body
                    .contains("### Speaker notes\n\nHeading\nSay\nthis token=[REDACTED]"),
                "break {line_break}: {}",
                plan.body
            );
            assert!(!plan.body.contains("abcdefghijklmnop"));
        }
    }

    #[test]
    fn transcripts_drop_timing_metadata_and_markup() {
        let vtt = b"WEBVTT\n\nNOTE private cue note\nskip me\n\nintro-id\n00:00:01.000 --> 00:00:02.000\n<v Alice>Hello</v> world\n\n00:00:03.000 --> 00:00:04.000\n1 < 2 and literal --> arrow\n";
        let text = extract_transcript(vtt, true).unwrap();
        assert_eq!(text.trim(), "Hello world\n\n1 < 2 and literal --> arrow");
        assert!(!text.contains("intro-id"));
        let srt = b"1\n00:00:01,000 --> 00:00:02,000\n12345\n\n2\n00:00:03,000 --> 00:00:04,000\nSecond line\n";
        let text = extract_transcript(srt, false).unwrap();
        assert_eq!(text.trim(), "12345\n\nSecond line");
    }

    #[test]
    fn a_whitespace_only_separator_line_still_ends_a_cue() {
        let srt = b"1\n00:00:01,000 --> 00:00:02,000\nHello\n \n2\n00:00:03,000 --> 00:00:04,000\nWorld\n";
        assert_eq!(
            extract_transcript(srt, false).unwrap().trim(),
            "Hello\n\nWorld"
        );
        let vtt =
            b"WEBVTT\n\n00:00.000 --> 00:01.000\nHello\n\t\n2\n00:02.000 --> 00:03.000\nWorld\n";
        assert_eq!(
            extract_transcript(vtt, true).unwrap().trim(),
            "Hello\n\nWorld"
        );
        let crlf = b"1\r\n00:00:01,000 --> 00:00:02,000\r\nHello\r\n  \r\n2\r\n00:00:03,000 --> 00:00:04,000\r\nWorld\r\n";
        assert_eq!(
            extract_transcript(crlf, false).unwrap().trim(),
            "Hello\n\nWorld"
        );
    }

    #[test]
    fn webvtt_keeps_ruby_base_text_searchable() {
        let input = "WEBVTT\n\n00:00.000 --> 00:01.000\n\
            Visit <ruby.place>東<rt>とう</rt>京<rt.reading><i>きょう</i></ruby>駅.\n\
            <v Narrator> Next <ruby>漢<rt>かん\nKàn</rt>字<rt>じ</rt></ruby> &amp; kana.</v>\n";
        assert_eq!(
            extract_transcript(input.as_bytes(), true).unwrap().trim(),
            "Visit 東京駅.\nNext 漢字 & kana."
        );
    }

    #[test]
    fn webvtt_ruby_does_not_swallow_unrelated_cue_text() {
        let input = b"WEBVTT\n\n00:00.000 --> 00:01.000\n\
            <rt>outside</rt> &lt;rt&gt;literal&lt;/rt&gt;\n\
            <ruby>base<rt>unfinished\n\n00:01.000 --> 00:02.000\n\
            still here</rt></ruby>\n";
        assert_eq!(
            extract_transcript(input, true).unwrap().trim(),
            "outside <rt>literal</rt>\nbaseunfinished\n\nstill here"
        );
        let srt = b"1\n00:00:00,000 --> 00:00:01,000\n<ruby>A<rt>B</rt></ruby>\n";
        assert_eq!(extract_transcript(srt, false).unwrap().trim(), "AB");
    }

    #[test]
    fn webvtt_decodes_character_references_in_cue_text() {
        for (payload, expected) in [
            (
                "AT&amp;T: 1 &lt; 2 &gt; 0, a&nbsp;b &lrm;left &rlm;right",
                "AT&T: 1 < 2 > 0, a\u{a0}b \u{200e}left \u{200f}right",
            ),
            (
                "&#39;caf&#233;&#39; &#x1F642; &trade; &NotEqualTilde;",
                "'café' 🙂 ™ ≂\u{338}",
            ),
            ("&notit; &copy 2026 &#65 &#x41 &#X41", "¬it; © 2026 A A A"),
            (
                "&#0; &#xD800; &#1114112; &#128; &#999999999999999999999;",
                "� � � € �",
            ),
            (
                "&unknown; &#; &#x; bare & ampersand &amp;",
                "&unknown; &#; &#x; bare & ampersand &",
            ),
        ] {
            let input = format!("WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n{payload}\n");
            assert_eq!(
                extract_transcript(input.as_bytes(), true).unwrap().trim(),
                expected,
                "cue payload {payload:?}"
            );
        }
    }

    #[test]
    fn webvtt_decodes_once_without_reparsing_or_joining_markup() {
        for (payload, expected) in [
            (
                "<v Alice><b>AT&amp;T</b> &lt;b&gt;literal&lt;/b&gt;</v>",
                "AT&T <b>literal</b>",
            ),
            ("&amp;lt; &amp;amp;", "&lt; &amp;"),
            ("&am<b></b>p; &#x<i></i>41;", "&amp; &#x41;"),
            ("<unknown>&amp;</unknown>", "<unknown>&</unknown>"),
            ("1 < 2 &amp;", "1 < 2 &"),
            (
                "<v Alice><b>First &amp;\nSecond &lt;third&gt;</b></v>",
                "First &\nSecond <third>",
            ),
            ("&am\np;", "&am\np;"),
        ] {
            let input = format!("WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n{payload}\n");
            assert_eq!(
                extract_transcript(input.as_bytes(), true).unwrap().trim(),
                expected,
                "cue payload {payload:?}"
            );
        }
    }

    #[test]
    fn srt_keeps_character_references_literal() {
        let input =
            b"1\n00:00:01,000 --> 00:00:02,000\n<b>AT&amp;T</b> &lt;b&gt;literal&lt;/b&gt; &#65;\n";
        assert_eq!(
            extract_transcript(input, false).unwrap().trim(),
            "AT&amp;T &lt;b&gt;literal&lt;/b&gt; &#65;"
        );
    }

    #[test]
    fn subrip_matches_emphasis_tags_case_insensitively() {
        let cue = "<B>WARNING</b> <i>Recheck</I> <U>today</U>. <Button> <I-tag> 1 < 2";
        let input = format!("1\n00:00:01,000 --> 00:00:02,000\n{cue}\n");
        assert_eq!(
            extract_transcript(input.as_bytes(), false).unwrap().trim(),
            "WARNING Recheck today. <Button> <I-tag> 1 < 2"
        );
        let comparisons = "A < B > C. A < I > C. A < U > C.";
        assert_eq!(
            extract_transcript(comparisons.as_bytes(), false)
                .unwrap()
                .trim(),
            comparisons
        );
        assert_eq!(
            extract_transcript(b"<B>Text</B>", true).unwrap().trim(),
            "<B>Text</B>"
        );
    }

    #[test]
    fn subrip_keeps_literal_times_and_strips_strikethrough() {
        let srt = b"1\n00:00:01,000 --> 00:00:03,000\n<12:15>\n\n2\n00:00:03,000 --> 00:00:04,000\narchi<s>tec</s>ture <S>old</S> <style> A < S > B\n";
        assert_eq!(
            extract_transcript(srt, false).unwrap().trim(),
            "<12:15>\n\narchitecture old <style> A < S > B"
        );
        let vtt =
            b"WEBVTT\n\n00:00:01.000 --> 00:00:03.000\nA <00:01.500>word<00:02.000> <s>here</s>\n";
        assert_eq!(
            extract_transcript(vtt, true).unwrap().trim(),
            "A word <s>here</s>"
        );
    }

    #[test]
    fn srt_drops_position_override_blocks() {
        let input = concat!(
            "1\n00:00:01,000 --> 00:00:02,000\n",
            "{\\an8}Above <i>{\\i1}the{\\i0}</i> speaker\n\n",
            "2\n00:00:03,000 --> 00:00:04,000\n",
            "Set {name} in {\\unclosed\n",
        );
        assert_eq!(
            extract_transcript(input.as_bytes(), false).unwrap().trim(),
            "Above the speaker\n\nSet {name} in {\\unclosed"
        );
        let vtt = b"WEBVTT\n\n00:01.000 --> 00:02.000\n{\\an8}Literal\n";
        assert_eq!(
            extract_transcript(vtt, true).unwrap().trim(),
            "{\\an8}Literal"
        );
    }

    #[test]
    fn srt_strips_font_formatting_from_the_document_plan() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("captions.srt");
        fs::write(
            &file,
            concat!(
                "1\n00:00:01,000 --> 00:00:02,000\n",
                "<font color=\"#ff0000\"><b>Proceed now.</b></font>\n\n",
                "2\n00:00:03,000 --> 00:00:04,000\n",
                "<FONT FACE=\"Courier New\" SIZE=\"18\">Ready.</FONT> <font-size> 1 < 2\n",
            ),
        )
        .unwrap();

        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(
            plan.body
                .contains("Proceed now.\n\nReady. <font-size> 1 < 2")
        );
    }

    #[test]
    fn webvtt_decoded_text_is_sanitized_before_the_document_plan() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("captions.vtt");
        fs::write(
            &file,
            "WEBVTT\n\nNOTE annotation\nCOMMENT_SENTINEL\n\n00:00:01.000 --> 00:00:02.000\nKnown fact AT&amp;T token&#61;abcdefghijklmnop\nLiteral &lt;b&gt;sample&lt;/b&gt; &amp;lt;\n",
        )
        .unwrap();
        let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        assert!(plan.body.contains("Known fact AT&T"));
        assert!(plan.body.contains("token=[REDACTED]"));
        assert!(plan.body.contains("Literal <b>sample</b> &lt;"));
        assert!(!plan.body.contains("abcdefghijklmnop"));
        assert!(!plan.body.contains("COMMENT_SENTINEL"));
    }

    #[test]
    fn webvtt_entity_expansion_respects_the_working_text_limit() {
        // &nGt; has five input bytes and expands to six UTF-8 bytes.
        let payload = "&nGt;".repeat(MAX_WORKING_TEXT_BYTES / 6 + 1);
        assert!(payload.len() < MAX_WORKING_TEXT_BYTES);
        let input = format!("WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n{payload}\n");
        assert!(extract_transcript(input.as_bytes(), true).is_err());
    }

    #[test]
    fn webvtt_distinguishes_cue_identifiers_from_metadata_blocks() {
        let vtt = b"WEBVTT\n\n\
            STYLE\n::cue { color: lime; }\n\n\
            REGION\nid:intro\nwidth:40%\n\n\
            NOTE a comment\nNot spoken\n\n\
            STYLE\n00:00.000 --> 00:01.000\nFirst\n\n\
            REGION\n00:01.000 --> 00:02.000\nSecond\n\n\
            NOTE\n00:02.000 --> 00:03.000\nThird\n\n\
            NOTE followup\n00:03.000 --> 00:04.000\nFourth\n";
        assert_eq!(
            extract_transcript(vtt, true).unwrap().trim(),
            "First\n\nSecond\n\nThird\n\nFourth"
        );
    }

    #[test]
    fn webvtt_keeps_cues_whose_identifiers_only_start_with_note() {
        let vtt = b"WEBVTT\n\nNOTE an actual comment\nNot spoken\n\nNOTEworthy\n00:00:01.000 --> 00:00:02.000\nKeep this fact\n\nNOTE123\n00:00:03.000 --> 00:00:04.000\nKeep this too\n\nNOTE\tanother comment\nNot spoken either\n\nNOTE\nNot spoken at all\n";
        assert_eq!(
            extract_transcript(vtt, true).unwrap().trim(),
            "Keep this fact\n\nKeep this too"
        );
    }

    #[test]
    fn transcripts_accept_each_supported_line_terminator() {
        let vtt = "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nFirst fact\n\n00:00:03.000 --> 00:00:04.000\nSecond fact\n";
        let srt = "1\n00:00:01,000 --> 00:00:02,000\nFirst fact\n\n2\n00:00:03,000 --> 00:00:04,000\nSecond fact\n";
        for newline in ["\n", "\r\n", "\r"] {
            for (input, webvtt) in [(vtt, true), (srt, false)] {
                let input = input.replace('\n', newline);
                assert_eq!(
                    extract_transcript(input.as_bytes(), webvtt).unwrap().trim(),
                    "First fact\n\nSecond fact",
                    "line terminator {newline:?}, WebVTT={webvtt}"
                );
            }
        }
    }

    #[test]
    fn transcripts_keep_cues_after_more_than_one_blank_line() {
        let vtt = "WEBVTT\n\n\n00:00:01.000 --> 00:00:02.000\nFirst fact\n\n\n00:00:03.000 --> 00:00:04.000\nSecond fact\n";
        let srt = "1\n00:00:01,000 --> 00:00:02,000\nFirst fact\n\n\n2\n00:00:03,000 --> 00:00:04,000\nSecond fact\n";
        for newline in ["\n", "\r\n", "\r"] {
            for (input, webvtt) in [(vtt, true), (srt, false)] {
                let input = input.replace('\n', newline);
                assert_eq!(
                    extract_transcript(input.as_bytes(), webvtt).unwrap().trim(),
                    "First fact\n\nSecond fact",
                    "line terminator {newline:?}, WebVTT={webvtt}"
                );
            }
        }
    }

    #[test]
    fn subtitle_cues_are_sanitized_before_the_document_plan() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("captions.vtt");
        for identifier in ["NOTE123", "ordinary-cue"] {
            for newline in ["\n", "\r\n", "\r"] {
                let input = format!(
                    "WEBVTT\n\nNOTE annotation\nCOMMENT_SENTINEL\n\n{identifier}\n00:00:01.000 --> 00:00:02.000\nKeep this fact token=abcdefghijklmnop\n"
                )
                .replace('\n', newline);
                fs::write(&file, input).unwrap();
                let plan = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
                assert!(plan.body.contains("Keep this fact token=[REDACTED]"));
                assert!(!plan.body.contains("abcdefghijklmnop"));
                assert!(!plan.body.contains("COMMENT_SENTINEL"));
            }
        }
    }

    #[test]
    fn unsafe_sources_prefixes_and_malformed_archives_fail_closed() {
        let temp = TempDir::new().unwrap();
        let bad = temp.path().join("bad.docx");
        fs::write(&bad, b"not a zip").unwrap();
        assert!(plan_document(&bad, "w", "p", DEFAULT_DEST_PREFIX, None).is_err());
        let text = temp.path().join("a.txt");
        fs::write(&text, "hello").unwrap();
        assert!(plan_document(&text, "w", "p", "sessions", None).is_err());
        assert!(DocumentFormat::detect(Path::new("malware.exe")).is_err());

        let oversized = temp.path().join("oversized.txt");
        File::create(&oversized)
            .unwrap()
            .set_len(MAX_SOURCE_BYTES + 1)
            .unwrap();
        assert!(plan_document(&oversized, "w", "p", DEFAULT_DEST_PREFIX, None).is_err());

        assert!(
            extract(
                DocumentFormat::Text,
                Path::new("large.txt"),
                &vec![b'x'; MAX_WORKING_TEXT_BYTES + 1]
            )
            .is_err()
        );

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&text, temp.path().join("link.txt")).unwrap();
            assert!(
                plan_document(
                    &temp.path().join("link.txt"),
                    "w",
                    "p",
                    DEFAULT_DEST_PREFIX,
                    None
                )
                .is_err()
            );
        }
    }

    #[test]
    fn zip_preflight_refuses_excessive_claimed_expansion() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("large.docx");
        write_zip(&file, &[("word/document.xml", &"x".repeat(65))]);
        let bytes = fs::read(file).unwrap();
        assert!(preflight_zip_with_limits(&bytes, 10, 64, 128).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn manifest_cannot_replace_the_source_document() {
        let temp = TempDir::new().unwrap();
        let source_dir = temp.path().join("input");
        fs::create_dir(&source_dir).unwrap();
        let file = source_dir.join("report.txt");
        let original = b"Original research notes.\n";
        fs::write(&file, original).unwrap();
        let alias_dir = temp.path().join("alias");
        std::os::unix::fs::symlink(&source_dir, &alias_dir).unwrap();

        let server = MockServer::start(&[("w", "p")]);
        for (manifest, apply) in [(&file, false), (&alias_dir.join("report.txt"), true)] {
            let mut args = apply_args(&file, &server.url, manifest);
            args.apply = apply;
            let error = run(args).await.unwrap_err();
            assert!(error.to_string().contains("--manifest-out"), "{error:#}");
            assert_eq!(fs::read(&file).unwrap(), original);
        }
        assert!(server.state().requests.is_empty());

        let manifest = temp.path().join("manifest.json");
        let mut args = apply_args(&file, &server.url, &manifest);
        args.apply = false;
        run(args).await.unwrap();
        let recorded: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(recorded["status"], "planned");
        assert_eq!(fs::read(&file).unwrap(), original);
    }

    #[tokio::test]
    async fn apply_is_conditional_idempotent_and_refuses_foreign_pages() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("notes.md");
        fs::write(&file, "# Notes\n\nOne durable fact.").unwrap();
        let server = MockServer::start(&[("w", "p")]);
        let manifest = temp.path().join("manifest.json");

        run(apply_args(&file, &server.url, &manifest))
            .await
            .unwrap();
        assert_eq!(server.state().stored_versions(), 1);
        assert!(
            server
                .state()
                .pages
                .values()
                .flatten()
                .all(|version| version.arguments["create_only"] == true)
        );
        run(apply_args(&file, &server.url, &manifest))
            .await
            .unwrap();
        assert_eq!(server.state().stored_versions(), 1);
        let recorded: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(recorded["status"], "present");

        let other = temp.path().join("foreign.md");
        fs::write(&other, "A different document.").unwrap();
        let planned = plan_document(&other, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        server.state().pages.insert(
            ("w".into(), "p".into(), planned.destination_path.clone()),
            vec![StoredVersion {
                page_id: "someone-else".into(),
                body: format!(
                    "# Hand written\n\n{}",
                    provenance_marker(&planned.import_key)
                ),
                arguments: serde_json::Value::Null,
            }],
        );
        let error = run(apply_args(&other, &server.url, &manifest))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("did not write"), "{error:#}");
        assert_eq!(
            server
                .state()
                .chain("w", "p", &planned.destination_path)
                .len(),
            1
        );
        let recorded: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(recorded["status"], "failed");
    }

    #[tokio::test]
    async fn a_rerun_over_its_own_page_with_other_text_says_what_to_do() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("notes.md");
        fs::write(&file, "set DB_PASSWORD=hunter2hunter2 now").unwrap();
        let server = MockServer::start(&[("w", "p")]);
        let manifest = temp.path().join("manifest.json");
        let planned = plan_document(&file, "w", "p", DEFAULT_DEST_PREFIX, None).unwrap();
        // What a 3.7.5 import left on the server: its scrub passed the
        // assignment through and the server redacted it with its own marker.
        let stored = planned
            .body
            .replace("DB_PASSWORD=[REDACTED]", "[REDACTED:env_secret]");
        assert_ne!(stored, planned.body);
        server.state().pages.insert(
            ("w".into(), "p".into(), planned.destination_path.clone()),
            vec![StoredVersion {
                page_id: "earlier-import".into(),
                body: stored.clone(),
                arguments: serde_json::Value::Null,
            }],
        );

        let error = run(apply_args(&file, &server.url, &manifest))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("did not write"), "{error}");
        assert!(error.contains("an import of this same file"), "{error}");
        assert!(
            error.contains(&format!(
                "ai-memory delete-page --workspace \"w\" --project \"p\" --path \"{}\"",
                planned.destination_path
            )),
            "{error}"
        );
        // Still a refusal: the stored page is untouched.
        let state = server.state();
        let chain = state.chain("w", "p", &planned.destination_path);
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].body, stored);
        drop(state);
        let recorded: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(recorded["status"], "failed");
    }

    #[tokio::test]
    async fn a_failed_rerun_read_marks_the_document_manifest_failed() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("notes.md");
        fs::write(&file, "# Notes\n\nOne durable fact.").unwrap();
        let server = MockServer::start(&[("w", "p")]);
        let manifest = temp.path().join("manifest.json");
        let recorded = || -> serde_json::Value {
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap()
        };

        run(apply_args(&file, &server.url, &manifest))
            .await
            .unwrap();
        let page_id = recorded()["page_id"].clone();
        server.state().fail_read_page = true;
        let error = run(apply_args(&file, &server.url, &manifest))
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("503"), "{error:#}");
        let failure = recorded();
        assert_eq!(failure["status"], "failed");
        assert!(failure["error"].as_str().unwrap().contains("refused write"));
        assert!(
            failure["error"].as_str().unwrap().contains("503"),
            "{failure}"
        );
        assert_eq!(server.state().stored_versions(), 1);

        server.state().fail_read_page = false;
        run(apply_args(&file, &server.url, &manifest))
            .await
            .unwrap();
        assert_eq!(recorded()["status"], "present");
        assert_eq!(recorded()["page_id"], page_id);
        assert_eq!(server.state().stored_versions(), 1);
    }

    /// The server returns 12,000 characters of a body unless asked for more,
    /// and never more than 64,000 (#1827). A rerun asks for the ceiling, so a
    /// long document it wrote is still found present; a page past the ceiling
    /// cannot be compared and fails with that reason, not as a foreign page.
    #[tokio::test]
    async fn a_rerun_compares_long_documents_whole_or_says_why_it_cannot() {
        let temp = TempDir::new().unwrap();
        let server = MockServer::start(&[("w", "p")]);
        let manifest = temp.path().join("manifest.json");
        let recorded = || -> serde_json::Value {
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap()
        };
        let line = "The importer keeps every rerun idempotent.\n";

        let long = temp.path().join("long.md");
        fs::write(&long, line.repeat(500)).unwrap();
        run(apply_args(&long, &server.url, &manifest))
            .await
            .unwrap();
        run(apply_args(&long, &server.url, &manifest))
            .await
            .unwrap();
        assert_eq!(recorded()["status"], "present");
        assert_eq!(server.state().stored_versions(), 1);

        let longer = temp.path().join("longer.md");
        fs::write(&longer, line.repeat(1600)).unwrap();
        run(apply_args(&longer, &server.url, &manifest))
            .await
            .unwrap();
        let error = run(apply_args(&longer, &server.url, &manifest))
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("longer than memory_read_page returns"),
            "{message}"
        );
        assert!(!message.contains("did not write"), "{message}");
        assert_eq!(recorded()["status"], "failed");
        assert_eq!(server.state().stored_versions(), 2);
    }
    #[test]
    fn office_relationship_prefix_is_not_fixed() {
        let temp = TempDir::new().unwrap();
        let workbook = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:rel="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" rel:id="rId1"/></sheets></workbook>"#;
        let worksheet_relations = r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
        let xlsx = temp.path().join("alternate-prefix.xlsx");
        write_zip(
            &xlsx,
            &[
                ("xl/workbook.xml", workbook),
                ("xl/_rels/workbook.xml.rels", worksheet_relations),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row><c><v>42</v></c></row></sheetData></worksheet>"#,
                ),
            ],
        );
        let text = extract_xlsx(&fs::read(xlsx).unwrap()).unwrap();
        assert!(
            text.contains("## Sheet: Data") && text.contains("42"),
            "{text}"
        );
        let presentation = r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:rel="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="1" rel:id="rId1"/></p:sldIdLst></p:presentation>"#;
        let slide_relations = r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#;
        let pptx = temp.path().join("alternate-prefix.pptx");
        write_zip(
            &pptx,
            &[
                ("ppt/presentation.xml", presentation),
                ("ppt/_rels/presentation.xml.rels", slide_relations),
                (
                    "ppt/slides/slide1.xml",
                    "<slide><p><t>Slide body</t></p></slide>",
                ),
            ],
        );
        let text = extract_pptx(&fs::read(pptx).unwrap()).unwrap();
        assert!(
            text.contains("## Slide 1") && text.contains("Slide body"),
            "{text}"
        );
    }

    #[test]
    fn office_relationship_id_resolves_namespace_and_scope() {
        let relationships = r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
        let transitional = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        let strict = "http://purl.oclc.org/ooxml/officeDocument/relationships";
        for uri in [transitional, strict] {
            // A sheet may declare its prefix locally, even if an ancestor used it for something else.
            let xml = format!(
                r#"<workbook xmlns:r="urn:wrong"><sheets><sheet xmlns:r="{uri}" name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#
            );
            assert_eq!(
                xlsx_sheet_order(&xml, relationships).unwrap(),
                vec![("Data".into(), "xl/worksheets/sheet1.xml".into())]
            );
        }
        let escaped = r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationsh&#105;ps"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        assert_eq!(
            xlsx_sheet_order(escaped, relationships).unwrap(),
            vec![("Data".into(), "xl/worksheets/sheet1.xml".into())]
        );
        let bad_entity = r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationsh&nope;ps"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        assert!(xlsx_sheet_order(bad_entity, relationships).is_err());
        let both = [r#"r:id="rId1" q:id="rId2""#, r#"q:id="rId2" r:id="rId1""#];
        for attrs in both {
            let xml = format!(
                r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:q="http://schemas.openxmlformats.org/officeDocument/2006/relationsh&#105;ps"><sheets><sheet name="Data" sheetId="1" {attrs}/></sheets></workbook>"#
            );
            assert!(xlsx_sheet_order(&xml, relationships).is_err(), "{xml}");
        }
        for xml in [
            r#"<workbook xmlns:r="urn:wrong"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            r#"<workbook xmlns="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" id="rId1"/></sheets></workbook>"#,
            r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet xmlns:r="urn:wrong" name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ] {
            assert!(xlsx_sheet_order(xml, relationships).is_err(), "{xml}");
        }
    }
}
