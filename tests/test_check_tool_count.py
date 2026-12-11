#!/usr/bin/env python3
"""Unit tests for scripts/check-tool-count.sh."""

import pathlib
import shutil
import subprocess
import tempfile
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "check-tool-count.sh"


def usable_bash() -> str | None:
    """The `bash` on PATH, but only when it can actually run a command.

    `shutil.which` finds an interpreter that cannot run: on Windows the WSL
    launcher sits at `C:\\Windows\\system32\\bash.exe` even when no
    distribution can start, so every gate below would fail with an exit status
    and no stderr instead of skipping. One `true` is the cheapest proof.
    """
    found = shutil.which("bash")
    if not found:
        return None
    try:
        probe = subprocess.run(
            [found, "-c", "true"], capture_output=True, timeout=30, check=False
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return found if probe.returncode == 0 else None


BASH = usable_bash()


def registration(method: str, name: str | None = None) -> str:
    """One `#[tool(` registration, shaped like the MCP server's own."""
    renamed = f'        name = "{name}",\n' if name else ""
    return (
        "    #[tool(\n"
        f"{renamed}"
        '        description = "x",\n'
        "    )]\n"
        f"    async fn {method}(&self) -> String {{\n"
        '        String::new()\n'
        "    }\n"
    )


def write_tree(
    root: pathlib.Path,
    registered: list[tuple[str, str | None]],
    documented: list[str],
    *,
    heading: int | None = None,
    prose: int | None = None,
    agents: int | None = None,
    pt_heading: int | None = None,
    pt_prose: int | None = None,
    pt_documented: list[str] | None = None,
    guides: int | None = None,
    pt_guides: int | None = None,
) -> None:
    """A minimal repository whose count surfaces can be varied apart.

    Each surface defaults to the registered count. `pt_documented` defaults to
    `documented`, so passing it is how a test varies the mirror's table alone.
    """
    count = len(registered)
    heading = count if heading is None else heading
    prose = count if prose is None else prose
    agents = count if agents is None else agents
    pt_heading = count if pt_heading is None else pt_heading
    pt_prose = count if pt_prose is None else pt_prose
    pt_documented = documented if pt_documented is None else pt_documented
    guides = count if guides is None else guides
    pt_guides = guides if pt_guides is None else pt_guides

    source = root / "crates" / "ai-memory-mcp" / "src"
    source.mkdir(parents=True, exist_ok=True)
    (source / "server.rs").write_text(
        "".join(registration(method, name) for method, name in registered),
        encoding="utf-8",
    )

    docs = root / "docs"
    docs.mkdir(exist_ok=True)
    rows = "".join(f"| `{name}` | what it does |\n" for name in documented)
    (docs / "ARCHITECTURE.md").write_text(
        f"## MCP tool surface ({heading} tools)\n\n"
        f"The count is now {prose}.\n\n"
        "| Tool | Purpose |\n| --- | --- |\n"
        f"{rows}",
        encoding="utf-8",
    )
    mirror = docs / "pt-BR"
    mirror.mkdir(exist_ok=True)
    mirror_rows = "".join(f"| `{name}` | o que faz |\n" for name in pt_documented)
    (mirror / "ARCHITECTURE.md").write_text(
        f"## Superfície de ferramentas MCP ({pt_heading} ferramentas)\n\n"
        f"O orçamento é deliberado, mas a contagem agora é {pt_prose}, não 10.\n\n"
        "| Ferramenta | Propósito |\n| --- | --- |\n"
        f"{mirror_rows}",
        encoding="utf-8",
    )
    (docs / "install.md").write_text(
        f"Default `/mcp` exposes all {guides} tools.\n", encoding="utf-8"
    )
    (mirror / "install.md").write_text(
        f"O `/mcp` padrao expoe todas as {pt_guides} ferramentas.\n", encoding="utf-8"
    )
    (docs / "mcp-install.md").write_text(
        f"`ai-memory serve` exposes all {guides} tools by default.\n", encoding="utf-8"
    )
    (root / "AGENTS.md").write_text(
        f"The tool count is currently {agents}.\n", encoding="utf-8"
    )


@unittest.skipUnless(BASH, "no bash that can run a command")
class CheckToolCountTests(unittest.TestCase):
    def run_gate(self, root: pathlib.Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [BASH, str(SCRIPT), "--root", str(root)],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_names_and_counts_that_match_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_tree(
                root,
                [("memory_query", None), ("memory_recent", None)],
                ["memory_query", "memory_recent"],
            )
            result = self.run_gate(root)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_a_renamed_tool_is_rejected_when_the_count_still_matches(self):
        """The count is unchanged, so only the names give the drift away."""
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_tree(
                root,
                [("memory_query", None), ("memory_renamed", None)],
                ["memory_query", "memory_recent"],
            )
            result = self.run_gate(root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("memory_renamed", result.stderr)
            self.assertIn("memory_recent", result.stderr)

    def test_a_tool_renamed_through_the_attribute_is_read(self):
        """rmcp takes the name from `#[tool(name = ...)]`, not the method."""
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_tree(
                root,
                [("memory_query", "memory_search")],
                ["memory_search"],
            )
            self.assertEqual(self.run_gate(root).returncode, 0)

            # The same registration with the method name documented is drift.
            write_tree(
                root,
                [("memory_query", "memory_search")],
                ["memory_query"],
            )
            self.assertNotEqual(self.run_gate(root).returncode, 0)

    def test_a_table_row_that_disappeared_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_tree(
                root,
                [("memory_query", None), ("memory_recent", None)],
                ["memory_query"],
            )
            self.assertNotEqual(self.run_gate(root).returncode, 0)

    def test_a_prose_count_that_drifted_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_tree(
                root,
                [("memory_query", None), ("memory_recent", None)],
                ["memory_query", "memory_recent"],
                prose=1,
            )
            self.assertNotEqual(self.run_gate(root).returncode, 0)

    def test_a_stale_pt_br_count_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_tree(
                root,
                [("memory_query", None), ("memory_recent", None)],
                ["memory_query", "memory_recent"],
                pt_prose=1,
            )
            result = self.run_gate(root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("pt-BR", result.stderr)

    def test_a_pt_br_table_row_that_disappeared_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_tree(
                root,
                [("memory_query", None), ("memory_recent", None)],
                ["memory_query", "memory_recent"],
                pt_documented=["memory_query"],
            )
            result = self.run_gate(root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("memory_recent", result.stderr)

    def test_a_stale_install_guide_count_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_tree(
                root,
                [("memory_query", None), ("memory_recent", None)],
                ["memory_query", "memory_recent"],
                guides=1,
            )
            self.assertNotEqual(self.run_gate(root).returncode, 0)

            write_tree(
                root,
                [("memory_query", None), ("memory_recent", None)],
                ["memory_query", "memory_recent"],
                pt_guides=1,
            )
            result = self.run_gate(root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("pt-BR install.md", result.stderr)

    def test_a_tree_without_registrations_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_tree(root, [], [])
            self.assertNotEqual(self.run_gate(root).returncode, 0)


if __name__ == "__main__":
    unittest.main()
