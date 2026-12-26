# Code signing policy

**Status: signing is set up and waits on the certificate.** Windows releases
will carry an `ai-memory.exe` signed through SignPath Foundation, which gives
open source projects a certificate at no cost. The project applied on
2026-12-20 and the Foundation accepted it; signed releases start once it issues
the certificate. Releases up to and including 3.8.3 are unsigned, so
[check their checksum](#checking-a-download-today). Progress
is tracked in [#2772](https://github.com/akitaonrails/ai-memory/issues/2772).

The rest of this page is the policy signed releases follow, plus the privacy and
uninstall information the [Foundation's conditions](https://signpath.org/terms)
ask for.

## Attribution

Signed releases carry this notice:

> Free code signing provided by [SignPath.io](https://about.signpath.io),
> certificate by [SignPath Foundation](https://signpath.org)

Windows shows "SignPath Foundation" as the publisher of `ai-memory.exe`,
because the certificate is issued to the Foundation.

## Team roles

| Role | Members | What the role does |
|---|---|---|
| Authors | [@akitaonrails](https://github.com/akitaonrails) | Can change the repository without another person's review. This is the only account with write access. |
| Reviewers | [@akitaonrails](https://github.com/akitaonrails) | Reviews every pull request from anyone else and records the result as a GitHub review before merging it, starting on 2026-12-20. |
| Approvers | [@akitaonrails](https://github.com/akitaonrails) | Approves or denies each signing request by hand. |

Everyone else contributes through
[pull requests](https://github.com/akitaonrails/ai-memory/pulls). Reviews cover
build scripts and CI workflows as well as source code, because a signature
vouches for what those produce. Pull requests merged before that date may not have
a GitHub review recorded.

Every account in the table must use multi-factor authentication. It is on for the
GitHub account. The SignPath account signs in with that GitHub account.
Signing requests are submitted by a SignPath CI user that can only submit, and
the approver approves each release-signing request by hand.

## What gets signed

- Only `ai-memory.exe`, built from this repository by the
  [`windows-release` workflow](https://github.com/akitaonrails/ai-memory/blob/main/.github/workflows/windows-release.yml)
  that the [`release` workflow](https://github.com/akitaonrails/ai-memory/blob/main/.github/workflows/release.yml)
  calls, on a GitHub-hosted runner, from a version tag.
- Each release needs its own manual approval. The approver checks that the
  request comes from that workflow and from the release's tag and commit.
- Binaries from other projects are never signed with this certificate. The
  Rust and C libraries ai-memory uses are compiled from source into
  `ai-memory.exe`.
- The desktop installer is an unsigned preview that is not attached to
  releases, so it is out of scope for now.

## Privacy policy

ai-memory records your coding sessions so later sessions can use them. It has no
telemetry, analytics or crash reporting, and it never checks for updates in the
background. What it records goes to the ai-memory server you configure, which by
default runs on your own machine at `127.0.0.1:49374`.

One transfer happens by default: the first server start downloads an embedding
model from Hugging Face. It sends none of your data, but Hugging Face and its CDN
see your IP address and the time of the request. `ai-memory setup` and
`ai-memory init` say so before that start, with the setting that turns it off.
Releases up to and including 3.7.6 do not show that notice.

| Connection | Default | What is sent | How to turn it off |
|---|---|---|---|
| Lifecycle hooks to the ai-memory server you configured | On for each agent you wire with `setup`, `install-hooks` or `ai-memory run` | Your prompts and bounded tool activity, after [best-effort credential redaction](security.md) | `ai-memory uninstall --only hooks --apply`, or exclude paths with [`[capture] ignore_paths`](marker-file.md) |
| Import of the agent history already on your disk, to the same server | On, once per empty project | Earlier local sessions for that project, redacted the same way | `backfill_on_start = false` |
| Local embedding model from `huggingface.co` (about 87 MB, once) | On | A file download, none of your data | `embedding_provider = "none"`, or [install the files offline](airgapped-install.md) |
| Language model provider | Off | Session records and page text | Leave `llm_provider`, `llm_fallbacks` and the `[llm.<task>]` tables unset |
| Hosted embedding provider | Off | The text of every stored page | Leave `embedding_provider` unset or `"local"` |
| Search reranker | Off | `llm` and `decisions-choice` send the query and candidate snippets to the provider; `local` only downloads a model from `huggingface.co` | Leave `reranker` unset |
| Admission webhooks | Off | Page path, metadata and text, to the URL you set | Configure none |
| `ai-memory upgrade`, `install.ps1`, `install.sh` | Only when you run them | A version lookup and download from GitHub | Do not run them |
| Provider and OIDC logins (`ai-memory auth login`) | Only when you run them | Credentials, to the service you sign in to, and again when a token is refreshed | Do not sign in, or remove the credential |
| Claude Desktop connection (`npx mcp-remote`) | Only if you wire Claude Desktop | A package download from the npm registry when Claude Desktop starts it, none of your data | `ai-memory uninstall --only mcp --apply` |

If you point ai-memory at a server someone else runs, that person can read what
your sessions record there. A repository you clone cannot redirect capture to a
server you have not registered yourself.

[`DATA_HANDLING.md`](../DATA_HANDLING.md) has the full account, including storage,
retention and deletion. Services you connect to follow their own policies:
[Hugging Face](https://huggingface.co/privacy),
[GitHub](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement),
[npm](https://docs.npmjs.com/policies/privacy), and whichever model provider you
configure. The coding agent you use with ai-memory has its own connections and
its own privacy policy.

## System changes and uninstall

`ai-memory setup` prints what it will change and waits for your confirmation.
`ai-memory setup --plan` prints the same plan and exits. On Windows, setup:

- creates the data directory;
- adds an `ai-memory` value under
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` that starts the server
  when you sign in (`--no-service` skips it);
- edits the configuration of each agent you select, after writing a timestamped
  backup of every file it touches.

`install.ps1` adds the install directory to your user `PATH` unless
`AI_MEMORY_NO_MODIFY_PATH=1` is set. The first `ai-memory run <agent>` wires that
agent if it is not wired yet; `--no-autowire` prevents this.

`ai-memory uninstall` lists what it would remove, and
`ai-memory uninstall --apply` removes it. Your stored memory stays unless you add
`--purge-data`, which also deletes the wiki, the database and the raw records.
Delete the data directory itself to remove what is left, such as the
configuration, tokens and downloaded models. Then delete
`%LOCALAPPDATA%\Programs\ai-memory` and its entry in your user `PATH`, or run
`scoop uninstall ai-memory` if you installed with Scoop.

## Checking a download today

Signed releases can also be checked with `Get-AuthenticodeSignature`; the
publisher shows as SignPath Foundation. Checksums still apply to every release.
Every release archive has a `.sha256` file beside it, and `install.ps1`,
`ai-memory upgrade` and Scoop all refuse an archive that does not match. To check
one by hand, follow
[the PowerShell steps in `docs/windows.md`](windows.md#if-smart-app-control-blocks-ai-memoryexe).
A checksum shows that the file is the one the release published. It does not
identify a publisher the way a signature does.

## Reporting a problem

Report a vulnerability privately as described in
[`SECURITY.md`](../SECURITY.md). You can also report
a signed file that breaks the Foundation's rules to
[support@signpath.io](mailto:support@signpath.io).
