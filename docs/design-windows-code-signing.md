# Design: signing the Windows release in CI

**Status: implemented; 3.8.1, 3.8.2, 3.8.3, 3.8.4, 3.8.5, 3.8.6 and 3.8.7 shipped unsigned while the certificate was pending.** This is the CI work that followed SignPath
Foundation accepting the project, which applied on 2026-12-20
([#2772](https://github.com/akitaonrails/ai-memory/issues/2772)). The text below
is the design record; see [Where the implementation differs](#where-the-implementation-differs). The public
policy is [`code-signing-policy.md`](code-signing-policy.md). SignPath behavior
below comes from its [terms](https://signpath.org/terms) and
[GitHub integration docs](https://docs.signpath.io/trusted-build-systems/github),
read on 2026-12-20.

## What to sign

| Artifact | Sign it? | Why |
|---|---|---|
| `ai-memory.exe` | Yes | It is the only PE file in the release, and the file Smart App Control blocks. The x86_64 and aarch64 builds are separate signing requests under the same policy. |
| `ai-memory-windows-<arch>.zip` | No | Authenticode does not cover a zip. It carries the signed exe and keeps its `.sha256`. |
| `install.ps1`, the wrapper and hook `.ps1` files | Not at first | They can carry a signature, but they are also published from the Linux job and in `ai-memory-hooks.tar.gz`, so signing them means moving those steps. |
| Desktop installer (`.msi`, NSIS `-setup.exe`) | Not at first | The terms say a project "must already be released in the form that should be signed", and these previews are not attached to releases. When they are, the bundled `ai-memory.exe` has to be the signed one before the installer around it is signed. |

## Work to finish before the first signing request

Embed a version resource. The v3.7.5 `ai-memory.exe` has no resource section,
and the terms require product name and product version on every signed binary,
enforced through SignPath's metadata restrictions. This needs a Windows-only
build step in `ai-memory-cli` that also works in the `windows-cross` job.

The terms also ask for in-install disclosure and an off switch when user data goes
to a system the user did not specify. The embedding model download sends no user
data, and `ai-memory setup` now names it in the plan with its off switch, so
nothing is left to do there.

## Where it goes in `release.yml`

The `windows` job currently builds, zips, hashes, smoke tests and uploads. Split
it into three jobs:

1. `windows-build` builds the exe and uploads it alone, as an artifact named
   `unsigned-windows-exe`. The name must not match `ai-memory-*`, because
   `github-release` downloads everything matching that pattern and would attach
   the unsigned file.
2. `windows-sign` (`ubuntu-latest`) submits that artifact with
   `signpath/github-action-submit-signing-request`, pinned to a commit like every
   other action, waits for approval, and uploads the result as
   `signed-windows-exe`.
3. `windows` downloads the signed exe, checks it, then runs today's zip, hash,
   smoke and upload steps. The check requires `Get-AuthenticodeSignature` to
   report `Valid`, the signer to be `SignPath Foundation`, a timestamp to be
   present, and the product version to equal the tag.

Nothing hashes the exe on its own. Everything that hashes the zip runs after step
3 without changes: the `.sha256` file, the checksums in the release notes, the
Scoop manifest (which reads the published `.sha256`), `install.ps1` and
`ai-memory upgrade`. The workflow produces no SBOM or attestation today. If one is
added, it has to describe the signed exe and the final zip, so it belongs after
step 3 as well.

The release notes gain the attribution line in the same change, and the
policy page's status paragraph is updated when the first signed release ships.

## Approval

SignPath requires a person to approve every release. The action waits 600 seconds
by default, so set `wait-for-completion-timeout-in-seconds` to 18000 (5 hours),
under GitHub's 6-hour job limit.

If approval is late or denied, `windows-sign` fails, and so `windows`,
`github-release`, `scoop` and `aur` do not run. Re-running the failed jobs should
submit a new request for the same exe, as long as the SignPath policy does not disallow
re-runs. Do not fall back to publishing an unsigned zip. Once users have been told
releases are signed, an unsigned one looks like tampering, and replacing the zip
later breaks its published checksum and the Scoop hash.

The Docker jobs do not wait for `github-release`, so `latest` would move to the new
version while the Windows approval is pending. Add `windows-sign` to the
`docker-manifest` job's `needs` to keep the two together.

A pre-release run against SignPath's `test-signing` policy, which usually has an
untrusted certificate and no approval step, can check the rest of the path.

## Identifiers and the secret

SignPath assigns these after acceptance:

- Organization id, project slug, signing policy slug (usually `release-signing`)
  and artifact configuration slug. None is secret, so they can sit in the
  workflow.
- `SIGNPATH_API_TOKEN`, a secret belonging to a SignPath CI user that may only
  submit requests. The approver is a separate, interactive account. Store the
  token in a GitHub environment limited to `v*` tags.

SignPath holds the private key in its hardware module, so CI never sees it. The
predefined GitHub.com trusted build system has to be linked to the SignPath
project, and every job leading to the request has to run on GitHub-hosted runners,
which is already the case.

In this repository a missing token must fail the release, unlike the optional
publishing secrets in `check-secrets`.

## What to expect on Windows

Microsoft says Smart App Control allows an app it has no verdict on when the
signing certificate comes from a
[CA in the Trusted Root Program](https://learn.microsoft.com/en-us/windows/apps/develop/smart-app-control/overview).
The certificate in the `cargo-nextest` 0.9.154 Windows build, a project on the
Foundation's list, is issued to `SignPath Foundation` by GlobalSign. Its chain ends
at GlobalSign Code Signing Root R45, which
[Microsoft's list of included roots](https://ccadb.my.salesforce-sites.com/microsoft/IncludedCACertificateReportForMSFTCSV)
marks as included for code signing. So a signed `ai-memory.exe` should pass. Neither
SignPath nor Microsoft says so for Foundation certificates specifically, and nobody
has tried it here with Smart App Control enforcing, so test that on the first signed
build.

SmartScreen is separate. Microsoft says a newly signed file
[can still trigger a warning](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation)
until the file or its certificate has enough reputation.

## Where the implementation differs

- The three jobs live in a reusable workflow,
  `.github/workflows/windows-release.yml`, that `release.yml` calls with
  `signing-policy: release-signing`. A manual `workflow_dispatch` run uses only
  `test-signing` from a `v*` tag that the `v*.*.*` trigger does not match, so a
  test-signing run publishes nothing.
- The signed build does not restore a Rust build cache.
- Under a signing policy, a missing `SIGNPATH_API_TOKEN` fails the release. There
  is no skip for forks.
- For `release-signing` the package job checks a signer certificate, status
  `Valid`, signer `SignPath Foundation`, a timestamp, and that the embedded
  version equals the crate version. For `test-signing` it only checks that a
  signature exists and the version.
- A third policy value, `unsigned`, skips the sign job and packages the exe as
  built. The section above rules out falling back to it automatically;
  `release.yml` names it by hand, and did for 3.8.1, 3.8.2, 3.8.3, 3.8.4, 3.8.5, 3.8.6 and 3.8.7, because SignPath Foundation
  had not issued the certificate and no signed release had shipped yet. Set it
  back to `release-signing` once the certificate is issued.

## Questions for SignPath

- Does origin verification accept a build from a tag? Its documentation only
  describes allowed branch names.
- Is restoring a Rust build cache (`Swatinem/rust-cache`) in the release build
  acceptable, or must signed builds start clean?
- Does one maintainer holding all three roles satisfy the policy?
