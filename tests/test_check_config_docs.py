#!/usr/bin/env python3
"""Unit tests for scripts/check-config-docs.py."""

import importlib.util
import io
import pathlib
import tempfile
import textwrap
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT_PATH = REPO_ROOT / "scripts/check-config-docs.py"

spec = importlib.util.spec_from_file_location("check_config_docs", SCRIPT_PATH)
assert spec is not None and spec.loader is not None
check_config_docs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check_config_docs)


class CheckConfigDocsTests(unittest.TestCase):
    def test_extracts_uncommented_commented_and_scoped_indented_keys(self):
        template = textwrap.dedent(
            """\
            # Prose comment with `foo = 1` inside backticks is ignored.
            bind = "127.0.0.1:49374"
            # tcp_keepalive_secs = 60
            #   release_base_url = "https://mirror.example/releases"

            # Indented example subtable must NOT leak into subsequent top-level
            # `# key = ...` lines once the `#   ` block ends:
            #   [[llm_fallbacks]]
            #   provider = "openai"
            #   model = "gpt-5"
            #
            # llm_quota_cooldown_secs = 300

            #   [llm.consolidation]
            #   provider = "anthropic"
            #   [[llm.consolidation.fallbacks]]
            #   api_key_file = "/run/secrets/key"

            # [run]
            # exit_prompt = true
            #   [run.profiles.work.env]
            #   ANTHROPIC_BASE_URL = "https://gateway.example"

            [retrieval]
            # rerank_timeout_secs = 20
            """
        )
        with tempfile.TemporaryDirectory() as tmp:
            tmpl_path = pathlib.Path(tmp) / "config.default.toml"
            tmpl_path.write_text(template, encoding="utf-8")
            keys = check_config_docs.template_keys(tmpl_path)

        self.assertEqual(
            keys,
            [
                ("", "bind"),
                ("", "tcp_keepalive_secs"),
                ("", "release_base_url"),
                ("llm_fallbacks", "provider"),
                ("llm_fallbacks", "model"),
                ("", "llm_quota_cooldown_secs"),
                ("llm.<task>", "provider"),
                ("llm_fallbacks", "api_key_file"),
                ("run", "exit_prompt"),
                ("run", "profiles.<name>.env"),
                ("retrieval", "rerank_timeout_secs"),
            ],
        )

    def test_missing_key_reports_cleanly_for_external_and_relative_doc_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = pathlib.Path(tmp)
            tmpl = tmp_dir / "config.default.toml"
            doc = tmp_dir / "config-properties.md"
            tmpl.write_text(
                textwrap.dedent(
                    """\
                    bind = "127.0.0.1:49374"
                    [retrieval]
                    # rerank_timeout_secs = 20
                    """
                ),
                encoding="utf-8",
            )
            doc.write_text(
                textwrap.dedent(
                    """\
                    ## Top-level keys

                    | Key | Default | Env equivalent | Purpose |
                    | --- | --- | --- | --- |
                    | `bind` | `127.0.0.1:49374` | `AI_MEMORY_BIND` | Bind address. |
                    """
                ),
                encoding="utf-8",
            )

            stderr = io.StringIO()
            stdout = io.StringIO()
            # External path outside REPO_ROOT must not raise ValueError.
            rc = check_config_docs.check_files(
                tmpl, doc, REPO_ROOT, stderr=stderr, stdout=stdout
            )
            self.assertEqual(rc, 1)
            self.assertIn("retrieval.rerank_timeout_secs", stderr.getvalue())
            self.assertIn(str(doc), stderr.getvalue())

            # Relative path under root must format relative to root without raising.
            stderr_rel = io.StringIO()
            rel_doc = pathlib.Path("config-properties.md")
            prev_cwd = pathlib.Path.cwd()
            try:
                import os

                os.chdir(tmp_dir)
                rc_rel = check_config_docs.check_files(
                    pathlib.Path("config.default.toml"),
                    rel_doc,
                    tmp_dir,
                    stderr=stderr_rel,
                    stdout=io.StringIO(),
                )
            finally:
                os.chdir(prev_cwd)
            self.assertEqual(rc_rel, 1)
            self.assertIn("from config-properties.md", stderr_rel.getvalue())

    def test_dotted_keys_map_to_their_subtable(self):
        # `oauth.issuer` inside `[auth]` is the key `issuer` of `[auth.oauth]`:
        # the reference documents it there, not as an `oauth` row of `[auth]`.
        template = textwrap.dedent(
            """\
            [auth]
            secure_cookie = false
            #   oauth.issuer = "x"
            #   headers = [{ name = "Authorization", value_file = "s" }]
            """
        )
        in_subtable = textwrap.dedent(
            """\
            ## `[auth]`

            | Key | Default | Env equivalent | Purpose |
            | --- | --- | --- | --- |
            | `secure_cookie` | `false` | `X` | Cookie. |
            | `headers` | `[]` | `X` | An inline table is not a dotted key. |

            ## `[auth.oauth]`

            | Key | Default | Env equivalent | Purpose |
            | --- | --- | --- | --- |
            | `issuer` | unset | `X` | Issuer. |
            """
        )
        in_parent = textwrap.dedent(
            """\
            ## `[auth]`

            | Key | Default | Env equivalent | Purpose |
            | --- | --- | --- | --- |
            | `secure_cookie` | `false` | `X` | Cookie. |
            | `headers` | `[]` | `X` | An inline table is not a dotted key. |
            | `oauth` | unset | `X` | Wrong table. |
            """
        )
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = pathlib.Path(tmp)
            tmpl = tmp_dir / "config.default.toml"
            tmpl.write_text(template, encoding="utf-8")
            self.assertEqual(
                check_config_docs.template_keys(tmpl),
                [("auth", "secure_cookie"), ("auth.oauth", "issuer"), ("auth", "headers")],
            )
            doc = tmp_dir / "config-properties.md"
            doc.write_text(in_subtable, encoding="utf-8")
            self.assertEqual(
                check_config_docs.check_files(
                    tmpl, doc, tmp_dir, stderr=io.StringIO(), stdout=io.StringIO()
                ),
                0,
            )
            doc.write_text(in_parent, encoding="utf-8")
            stderr = io.StringIO()
            rc = check_config_docs.check_files(
                tmpl, doc, tmp_dir, stderr=stderr, stdout=io.StringIO()
            )
            self.assertEqual(rc, 1)
            self.assertIn("auth.oauth.issuer", stderr.getvalue())

    def test_repo_shipped_template_passes_and_covers_commented_sections(self):
        tmpl = REPO_ROOT / "crates/ai-memory-cli/templates/config.default.toml"
        doc = REPO_ROOT / "docs/config-properties.md"
        extracted = check_config_docs.template_keys(tmpl)
        # Guard against regressing back to uncommented-only (~41 keys).
        self.assertGreaterEqual(len(extracted), 180)
        self.assertIn(("", "rerank_timeout_secs"), extracted)
        self.assertIn(("retrieval", "observation_stream"), extracted)
        self.assertIn(("run", "exit_prompt"), extracted)
        self.assertIn(("query_answer", "max_context_tokens"), extracted)
        self.assertIn(("auth.oauth", "issuer"), extracted)
        self.assertIn(("auth.oauth", "client_origins"), extracted)
        self.assertEqual(
            check_config_docs.check_files(
                tmpl, doc, REPO_ROOT, stderr=io.StringIO(), stdout=io.StringIO()
            ),
            0,
        )


if __name__ == "__main__":
    unittest.main()
