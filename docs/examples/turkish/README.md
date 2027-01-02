# Turkish configuration example

This directory contains a secret-free [`config.tr.toml`](config.tr.toml)
template tuned for Turkish and mixed Turkish/English workspaces.

## What is tuned

1. **Interface language (`language = "tr"`):** Selects the Turkish CLI, help,
   diagnostics, and web UI catalogs (`docs/localization.md`).
2. **Multilingual embeddings:**
   - **Default (`bge-m3` via Ollama):** 1024 dimensions, strong Turkish/English
     cross-lingual recall without query prefixes (`ollama pull bge-m3`).
   - **Alternative (`local` / `multilingual-e5-small`):** Built-in 384-dim
     local model when you do not want to run Ollama.
3. **Dotless `ı` ↔ `i` FTS5 folding (`[search.fts] turkish_fold = true`):**
   SQLite's `unicode61` tokenizer folds `ç, ğ, ö, ş, ü` but keeps `ı` separate
   from `i`. Enabling `turkish_fold = true` lets ASCII queries such as `calisma`,
   `tarim`, and `isik` match `Çalışma`, `tarım`, and `Işık` at query time with
   no schema migration.
4. **Turkish + English stopwords:** Filters high-frequency Turkish and English
   function words (both accented and ASCII forms) before BM25 scoring.
5. **Consolidation token margin (`[consolidation]`):** Sets
   `input_token_safety_margin = 0.65` for Turkish agglutinative morphology and
   `output_language = "Turkish"` so generated wiki prose stays in Turkish.

## Usage

Back up your existing `config.toml`, merge the settings you need from
`config.tr.toml` (keeping your existing `[auth]` table last), then restart the
server and verify:

```sh
ai-memory status
ai-memory doctor
ai-memory embed     # Re-embed existing pages after changing embedding_model
```
