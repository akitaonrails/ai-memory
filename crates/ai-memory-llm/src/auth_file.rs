//! Shared JSON auth-file helpers for token-backed providers.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Serialize, de::DeserializeOwned};

use crate::error::{LlmError, LlmResult};

/// Upper bound on a credential file read. Credential JSON is small (even
/// an ADC service-account key is a few KiB); the cap exists so a
/// misconfigured path — a multi-GB file, a FIFO, a dangling symlink target —
/// fails with a size error instead of an unbounded allocation. Bound the
/// read itself (`take`), not a `metadata` length, which races a file that
/// grows between stat and read. Mirrors `api_key_file`.
pub(crate) const MAX_CREDENTIAL_FILE_BYTES: u64 = 1024 * 1024;

/// Why a capped credential read failed, so each caller keeps its own
/// error wording for the I/O case.
#[derive(Debug)]
pub(crate) enum CappedReadError {
    Io(std::io::Error),
    TooLarge,
}

/// Read a credential file of at most [`MAX_CREDENTIAL_FILE_BYTES`].
///
/// Drops a leading UTF-8 byte-order mark, which `serde_json` rejects:
/// Notepad and Windows PowerShell 5.1 save UTF-8 with one, and every caller
/// parses the bytes as JSON.
pub(crate) fn read_capped(path: &Path) -> Result<Vec<u8>, CappedReadError> {
    use std::io::Read as _;

    let mut buf = Vec::new();
    std::fs::File::open(path)
        .map_err(CappedReadError::Io)?
        .take(MAX_CREDENTIAL_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(CappedReadError::Io)?;
    if buf.len() as u64 > MAX_CREDENTIAL_FILE_BYTES {
        return Err(CappedReadError::TooLarge);
    }
    if buf.starts_with(b"\xEF\xBB\xBF") {
        buf.drain(..3);
    }
    Ok(buf)
}

/// [`read_capped`] for the shared auth file, with its error wording.
fn read_auth_file(path: &Path) -> LlmResult<Vec<u8>> {
    read_capped(path).map_err(|error| match error {
        CappedReadError::TooLarge => LlmError::Auth(format!(
            "auth file {} exceeds {MAX_CREDENTIAL_FILE_BYTES} bytes",
            path.display()
        )),
        CappedReadError::Io(e) => LlmError::Auth(format!("read auth file {}: {e}", path.display())),
    })
}

pub(crate) fn load_entry<T>(path: &Path, key: &str) -> LlmResult<Option<T>>
where
    T: DeserializeOwned,
{
    if !path.exists() {
        return Ok(None);
    }
    let bytes = read_auth_file(path)?;
    let mut value = serde_json::from_slice::<serde_json::Value>(&bytes)
        .map_err(|e| LlmError::Auth(format!("parse auth file {}: {e}", path.display())))?;
    let Some(entry) = value.as_object_mut().and_then(|obj| obj.remove(key)) else {
        return Ok(None);
    };
    if entry.get("type").and_then(serde_json::Value::as_str) != Some("oauth") {
        return Ok(None);
    }
    serde_json::from_value::<T>(entry.clone())
        .map(Some)
        .map_err(|_| {
            // serde quotes the offending value, and a value in the wrong field
            // of this file is usually a token. Describe the error from a copy
            // with every string blanked so the message never carries one.
            let detail = serde_json::from_value::<T>(redact_strings(entry)).map_or_else(
                |e| e.to_string(),
                |_| "entry does not match the expected shape".to_owned(),
            );
            LlmError::Auth(format!("parse {key} auth entry: {detail}"))
        })
}

fn redact_strings(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(_) => Value::String("<redacted>".to_owned()),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_strings).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(field, value)| (field, redact_strings(value)))
                .collect(),
        ),
        other => other,
    }
}

pub(crate) fn save_entry<T>(path: &Path, key: &str, entry: Option<T>) -> LlmResult<()>
where
    T: Serialize,
{
    let mut root = if path.exists() {
        let bytes = read_auth_file(path)?;
        serde_json::from_slice::<serde_json::Value>(&bytes)
            .map_err(|e| LlmError::Auth(format!("parse auth file {}: {e}", path.display())))?
    } else {
        serde_json::json!({})
    };
    if !root.is_object() {
        return Err(LlmError::Auth(format!(
            "auth file {} must contain a JSON object",
            path.display()
        )));
    }
    let Some(obj) = root.as_object_mut() else {
        return Err(LlmError::Auth(format!(
            "auth file {} must contain a JSON object",
            path.display()
        )));
    };
    match entry {
        Some(entry) => {
            obj.insert(key.to_string(), serde_json::to_value(entry)?);
        }
        None => {
            obj.remove(key);
        }
    }
    if obj.is_empty() {
        if path.exists() {
            std::fs::remove_file(path)
                .map_err(|e| LlmError::Auth(format!("remove auth file {}: {e}", path.display())))?;
        }
        return Ok(());
    }
    write_auth_file(path, &root)
}

/// Atomic write for credential files, mirroring the canonical
/// `ai_memory_wiki::write_atomic` dance (write tmp → fsync → rename)
/// with two deliberate differences: a predictable `<name>.json.tmp`
/// sibling name, and chmod 0600 on the tempfile *before* any bytes land
/// so auth material is never group/world-readable, even transiently.
///
/// `ai-memory-llm` deliberately does not depend on `ai-memory-wiki`
/// (git2/notify are too heavy to pull in for a write helper), so this
/// stays a copy — keep it in step with the canonical implementation.
fn write_auth_file(path: &Path, value: &serde_json::Value) -> LlmResult<()> {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| LlmError::Auth(format!("create auth dir {}: {e}", parent.display())))?;
    }
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value)?;
    {
        #[cfg(windows)]
        let mut file = {
            // Windows has no mode bits, so the temp file inherits its
            // parent's access list; a read grant above the data dir would
            // reach the token. Share mode 0 keeps every other opener out
            // while this handle is held (changing the access list is not a
            // shared-access request, so `icacls` still gets through), and
            // the old contents are only truncated once the narrowing
            // succeeded. Mirrors `config.rs` `write_secret_bytes`.
            use std::os::windows::fs::OpenOptionsExt as _;
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&tmp)
                .map_err(|e| LlmError::Auth(format!("open auth tmp {}: {e}", tmp.display())))?;
            crate::owner_only::restrict_to_owner(&tmp)
                .map_err(|e| LlmError::Auth(format!("restrict auth tmp {}: {e}", tmp.display())))?;
            file.set_len(0)
                .map_err(|e| LlmError::Auth(format!("truncate auth tmp {}: {e}", tmp.display())))?;
            file
        };
        #[cfg(not(windows))]
        let mut file = {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&tmp)
                .map_err(|e| LlmError::Auth(format!("open auth tmp {}: {e}", tmp.display())))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| {
                        LlmError::Auth(format!("chmod auth tmp {}: {e}", tmp.display()))
                    })?;
            }
            file
        };
        file.write_all(&bytes)
            .map_err(|e| LlmError::Auth(format!("write auth tmp {}: {e}", tmp.display())))?;
        file.sync_all()
            .map_err(|e| LlmError::Auth(format!("fsync auth tmp {}: {e}", tmp.display())))?;
    }
    std::fs::rename(&tmp, path)
        .map_err(|e| LlmError::Auth(format!("rename auth file {}: {e}", path.display())))?;
    Ok(())
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::*;

    /// Mirrors the entry shape stored by `openai_oauth` / `oidc` callers.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct TestEntry {
        #[serde(rename = "type")]
        kind: String,
        access: String,
        refresh: String,
        expires: u64,
    }

    fn sample_entry() -> TestEntry {
        TestEntry {
            kind: "oauth".into(),
            access: "access-x".into(),
            refresh: "refresh-y".into(),
            expires: 1_700_000_000_000,
        }
    }

    #[test]
    fn read_capped_bounds_allocation_and_reports_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.json");
        std::fs::write(&small, b"{}").unwrap();
        assert_eq!(read_capped(&small).unwrap(), b"{}");

        let big = dir.path().join("big.json");
        std::fs::write(&big, vec![b'x'; (MAX_CREDENTIAL_FILE_BYTES + 1) as usize]).unwrap();
        assert!(matches!(read_capped(&big), Err(CappedReadError::TooLarge)));

        let missing = dir.path().join("missing.json");
        assert!(matches!(read_capped(&missing), Err(CappedReadError::Io(_))));

        // Codex's auth.json and Google credentials are read here too.
        let bom = dir.path().join("bom.json");
        std::fs::write(&bom, b"\xEF\xBB\xBF{}").unwrap();
        assert_eq!(read_capped(&bom).unwrap(), b"{}");
    }

    #[test]
    fn round_trip_preserves_entry_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        save_entry(&path, "test", Some(sample_entry())).unwrap();
        let loaded = load_entry::<TestEntry>(&path, "test").unwrap();
        assert_eq!(loaded, Some(sample_entry()));
    }

    /// Windows editors and PowerShell 5.1 save UTF-8 with a byte-order mark.
    #[test]
    fn a_leading_utf8_bom_is_ignored_on_load_and_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        save_entry(&path, "test", Some(sample_entry())).unwrap();
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend(std::fs::read(&path).unwrap());
        std::fs::write(&path, bytes).unwrap();

        let loaded = load_entry::<TestEntry>(&path, "test").unwrap();
        assert_eq!(loaded, Some(sample_entry()));

        save_entry(&path, "other", Some(sample_entry())).unwrap();
        let kept = load_entry::<TestEntry>(&path, "test").unwrap();
        assert_eq!(kept, Some(sample_entry()));
    }

    #[test]
    fn load_missing_file_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let loaded = load_entry::<TestEntry>(&path, "test").unwrap();
        assert!(loaded.is_none());
    }

    #[test]
    fn load_malformed_json_returns_auth_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(&path, b"not json {{{").unwrap();
        let err = load_entry::<TestEntry>(&path, "test").unwrap_err();
        assert!(
            matches!(err, LlmError::Auth(ref msg) if msg.contains("parse auth file")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn load_returns_none_when_key_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        save_entry(&path, "other", Some(sample_entry())).unwrap();
        let loaded = load_entry::<TestEntry>(&path, "test").unwrap();
        assert!(loaded.is_none());
    }

    #[test]
    fn load_returns_none_for_non_oauth_entry_type() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "test": { "type": "api_key", "access": "a", "refresh": "b", "expires": 1 }
            }))
            .unwrap(),
        )
        .unwrap();
        let loaded = load_entry::<TestEntry>(&path, "test").unwrap();
        assert!(loaded.is_none(), "non-oauth entries must be ignored");
    }

    #[test]
    fn load_errors_when_oauth_entry_has_wrong_shape() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "test": { "type": "oauth", "access": "a" }
            }))
            .unwrap(),
        )
        .unwrap();
        let err = load_entry::<TestEntry>(&path, "test").unwrap_err();
        assert!(
            matches!(err, LlmError::Auth(ref msg) if msg.contains("parse test auth entry")),
            "unexpected error: {err}"
        );
    }

    /// A token written into a field of the wrong type (here `expires`, by a
    /// hand edit or a provisioning script) must not come back in the error,
    /// which reaches terminals, CI logs and captured hook output.
    #[test]
    fn wrong_type_error_does_not_echo_the_stored_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let secret = "sk-leak-0123456789abcdef";
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "test": { "type": "oauth", "access": "a", "refresh": "r", "expires": secret }
            }))
            .unwrap(),
        )
        .unwrap();
        let err = load_entry::<TestEntry>(&path, "test").unwrap_err();
        let LlmError::Auth(msg) = err else {
            panic!("unexpected error: {err}");
        };
        assert!(
            !msg.contains(secret),
            "auth entry error leaked the value: {msg}"
        );
        assert!(
            msg.contains("parse test auth entry") && msg.contains("invalid type: string"),
            "the error must still say what is wrong: {msg}"
        );
    }

    #[test]
    fn missing_field_error_still_names_the_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "test": { "type": "oauth", "access": "a", "expires": 1 }
            }))
            .unwrap(),
        )
        .unwrap();
        let err = load_entry::<TestEntry>(&path, "test").unwrap_err();
        assert!(
            matches!(err, LlmError::Auth(ref msg) if msg.contains("missing field `refresh`")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn save_preserves_sibling_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        save_entry(&path, "other", Some(sample_entry())).unwrap();
        save_entry(&path, "test", Some(sample_entry())).unwrap();
        let loaded_other = load_entry::<TestEntry>(&path, "other").unwrap();
        let loaded_test = load_entry::<TestEntry>(&path, "test").unwrap();
        assert_eq!(loaded_other, Some(sample_entry()));
        assert_eq!(loaded_test, Some(sample_entry()));
    }

    #[test]
    fn save_rejects_non_object_auth_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(&path, b"[1, 2, 3]").unwrap();
        let err = save_entry(&path, "test", Some(sample_entry())).unwrap_err();
        assert!(
            matches!(err, LlmError::Auth(ref msg) if msg.contains("must contain a JSON object")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn removing_last_entry_deletes_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        save_entry(&path, "test", Some(sample_entry())).unwrap();
        assert!(path.exists());
        save_entry::<TestEntry>(&path, "test", None).unwrap();
        assert!(!path.exists(), "last-entry removal deletes the auth file");
    }

    /// The real data dir path is canonical, so on Windows it carries the
    /// verbatim prefix; the restricted write must still succeed there.
    #[cfg(windows)]
    #[test]
    fn saved_file_is_restricted_through_a_canonical_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap();
        assert!(data.to_string_lossy().starts_with(r"\\?\"), "{data:?}");
        let path = data.join("auth.json");
        save_entry(&path, "test", Some(sample_entry())).unwrap();
        assert!(path.exists());
        assert!(!path.with_extension("json.tmp").exists());
    }

    /// A credential file beside a data dir another local account can read must
    /// not carry that grant itself, and no staging file may outlive the write.
    #[cfg(windows)]
    #[test]
    fn saved_file_drops_a_read_grant_inherited_from_above() {
        use std::path::Path;

        use crate::owner_only::{current_account_sid, windows_system32_tool};

        fn allowed_sids(path: &Path) -> Vec<String> {
            let scratch = tempfile::tempdir().unwrap();
            let saved = scratch.path().join("acl.txt");
            let output = std::process::Command::new(windows_system32_tool("icacls.exe"))
                .arg(path)
                .arg("/save")
                .arg(&saved)
                .arg("/q")
                .output()
                .unwrap();
            assert!(output.status.success(), "icacls /save failed: {output:?}");
            let raw = std::fs::read(&saved).unwrap();
            let units: Vec<u16> = raw
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let text = String::from_utf16_lossy(&units);
            let sddl = text.lines().nth(1).unwrap_or_default().to_owned();
            let dacl = sddl.split("D:").nth(1).unwrap_or_default();
            let dacl = dacl.split("S:").next().unwrap_or_default();
            dacl.split('(')
                .skip(1)
                .filter_map(|ace| {
                    let fields: Vec<&str> = ace.trim_end_matches(')').split(';').collect();
                    (fields.first() == Some(&"A")).then(|| fields.last().unwrap().to_string())
                })
                .collect()
        }

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let grant = std::process::Command::new(windows_system32_tool("icacls.exe"))
            .arg(&data)
            .args(["/grant", "*S-1-5-32-545:(OI)(CI)R", "/q"])
            .output()
            .unwrap();
        assert!(grant.status.success(), "{grant:?}");
        let control = data.join("control.txt");
        std::fs::write(&control, "not a secret").unwrap();
        assert!(
            allowed_sids(&control)
                .iter()
                .any(|sid| sid == "BU" || sid == "S-1-5-32-545"),
            "the test grant must reach a plain file in the data dir"
        );

        let path = data.join("auth.json");
        save_entry(&path, "test", Some(sample_entry())).unwrap();

        // `icacls /save` SDDL abbreviates the built-in local Administrator
        // (`S-1-5-21-...-500`, which GitHub Actions Windows runners use) as `LA`.
        let owner = current_account_sid().unwrap();
        let owner = if owner.starts_with("S-1-5-21-") && owner.ends_with("-500") {
            "LA".to_owned()
        } else {
            owner
        };
        let sids = allowed_sids(&path);
        assert!(
            !sids.is_empty() && sids.iter().all(|sid| *sid == owner),
            "the auth file must be readable by the owner alone, got {sids:?}"
        );
        assert!(
            !path.with_extension("json.tmp").exists(),
            "no staging file may outlive the write"
        );
    }

    #[cfg(unix)]
    #[test]
    fn saved_file_has_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        save_entry(&path, "test", Some(sample_entry())).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "auth file must be owner-read/write only");
    }

    #[test]
    fn successful_save_leaves_no_tmp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        save_entry(&path, "test", Some(sample_entry())).unwrap();
        let tmp = path.with_extension("json.tmp");
        assert!(!tmp.exists(), "leftover tmp file: {}", tmp.display());
    }

    #[test]
    fn now_ms_returns_plausible_epoch_millis() {
        let ms = now_ms();
        assert!(ms > 1_000_000_000_000, "expected epoch millis, got {ms}");
    }
}
