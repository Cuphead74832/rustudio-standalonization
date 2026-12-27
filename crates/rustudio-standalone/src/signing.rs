//! Per-computer Android signing key lifecycle.
//!
//! Every Android standalone exported from one studio installation is
//! signed with a key that belongs to that computer only: generated
//! fresh (OS-random password, `keytool` RSA keypair) on first studio
//! start into the studio data dir, never shipped with the studio and
//! never shared between computers. There is deliberately no
//! default/shared key fallback — if `keytool` is unavailable the
//! export fails with instructions instead of signing with a key
//! anyone else also has.
//!
//! Validity is long (30 years) so renewal is a rare event, but every
//! studio start checks the recorded expiry: once the key is inside
//! the renewal window (last year) or past expiry, a fresh keypair
//! replaces it automatically, so an export never signs with an
//! expired certificate. Tradeoff, documented for the user: a renewed
//! key is a *new signing identity* — Android treats an APK signed
//! with it as a different signer, so already-installed standalones
//! must be uninstalled before the renewed-key build installs (it
//! cannot update in place). `apksigner` key-rotation lineage would
//! avoid that, but lineage proofs need the old key signing the new
//! one (`apksigner rotate`), which only helps devices that already
//! trust the old key and complicates the per-computer story; with a
//! 30-year validity the reinstall cost lands at most once a
//! generation, so plain renewal is the chosen design.
//!
//! The keystore password is OS-random and stored beside the keystore
//! in the studio data dir (mode 0600 on Unix): whoever can read that
//! directory can sign as this computer, which is the same trust
//! boundary as the studio installation itself.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Certificate validity for a freshly generated key, in days
/// (~30 years). Android requires validity extending past 2033-10-22
/// for updates; 30 years clears that from any plausible start date.
pub const SIGNING_VALIDITY_DAYS: u32 = 30 * 365;

/// Renew when this much validity (or less) remains: one year, so a
/// key is replaced long before an export could sign with a
/// soon-to-expire certificate.
pub const RENEWAL_WINDOW_SECS: i64 = 365 * 24 * 60 * 60;

const STATE_FILE: &str = "android-signing.json";

/// What the studio knows about its Android signing key. Persisted as
/// JSON beside the keystore; the password lives here (see module
/// docs for the trust boundary).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningKeyInfo {
    pub keystore_path: PathBuf,
    pub alias: String,
    pub store_password: String,
    pub created_unix: i64,
    pub expires_unix: i64,
}

/// Pure renewal decision, unit-tested: renew when the key is expired
/// or inside the renewal window. A key with no recorded expiry
/// (`expires_unix <= 0`, e.g. a hand-placed state file) also renews.
pub fn signing_key_needs_renewal(now_unix: i64, expires_unix: i64) -> bool {
    expires_unix <= 0 || expires_unix - now_unix <= RENEWAL_WINDOW_SECS
}

/// Where the studio keeps its signing key: `<data dir>/rustudio/
/// standalone-signing/`. `None` when the platform has no data dir.
pub fn standalone_signing_dir() -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join("rustudio").join("standalone-signing"))
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    crate::payload::random_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Locates `keytool`: `$JAVA_HOME/bin`, then `PATH`.
pub fn find_keytool() -> Option<PathBuf> {
    find_tool("keytool", std::env::var_os("JAVA_HOME").map(PathBuf::from))
}

/// Locates `apksigner`: `$ANDROID_SDK_ROOT`/`$ANDROID_HOME`
/// build-tools (newest), then `PATH`.
pub fn find_apksigner() -> Option<PathBuf> {
    for var in ["ANDROID_SDK_ROOT", "ANDROID_HOME"] {
        if let Some(sdk) = std::env::var_os(var) {
            let build_tools = PathBuf::from(sdk).join("build-tools");
            if let Ok(entries) = std::fs::read_dir(&build_tools) {
                let mut versions: Vec<PathBuf> =
                    entries.flatten().map(|e| e.path()).collect();
                versions.sort();
                for version in versions.into_iter().rev() {
                    let candidate = version.join(if cfg!(windows) {
                        "apksigner.bat"
                    } else {
                        "apksigner"
                    });
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    find_tool("apksigner", None)
}

fn find_tool(name: &str, home: Option<PathBuf>) -> Option<PathBuf> {
    let exe = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    if let Some(home) = home {
        let candidate = home.join("bin").join(&exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(&exe))
        .find(|candidate| candidate.is_file())
}

fn load_state(dir: &Path) -> Option<SigningKeyInfo> {
    let text = std::fs::read_to_string(dir.join(STATE_FILE)).ok()?;
    let info: SigningKeyInfo = serde_json::from_str(&text).ok()?;
    info.keystore_path.is_file().then_some(info)
}

fn save_state(dir: &Path, info: &SigningKeyInfo) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let path = dir.join(STATE_FILE);
    let text = serde_json::to_string_pretty(info)
        .map_err(|e| format!("signing key state: {e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("writing {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Ensures this computer's Android signing key exists and is not
/// inside its renewal window, generating (or renewing) it with
/// `keytool` when needed. Called on every studio start and again
/// before an Android export. `dir` is [`standalone_signing_dir`] in
/// production; tests pass a temp dir.
///
/// Failure is explicit and never falls back to a shared key: no
/// `keytool` (no JDK) means an error naming what to install.
pub fn ensure_android_signing_key(dir: &Path) -> Result<SigningKeyInfo, String> {
    ensure_android_signing_key_at(dir, now_unix(), find_keytool())
}

fn ensure_android_signing_key_at(
    dir: &Path,
    now: i64,
    keytool: Option<PathBuf>,
) -> Result<SigningKeyInfo, String> {
    let existing = load_state(dir);
    if let Some(info) = &existing {
        if !signing_key_needs_renewal(now, info.expires_unix) {
            return Ok(info.clone());
        }
    }
    // Generation/renewal needs keytool; check before touching the
    // old keystore so a missing JDK leaves the current key intact.
    let keytool = keytool.ok_or_else(|| {
        "Android export needs a per-computer signing key, but `keytool` was not \
         found (install a JDK 17+ and make sure JAVA_HOME or PATH points at it). \
         No shared/default signing key is ever used."
            .to_string()
    })?;
    if let Some(info) = &existing {
        // Renewal: the old keystore is kept beside the new one
        // (renamed) so previously exported APKs remain
        // verifiable/inspectable; it is never used for new exports.
        let backup = dir.join(format!("android-signing-{}.keystore.bak", info.created_unix));
        let _ = std::fs::rename(&info.keystore_path, &backup);
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let alias = format!("standalone-{}", random_hex(6));
    let password = random_hex(24);
    let keystore_path = dir.join("android-signing.keystore");
    let _ = std::fs::remove_file(&keystore_path);
    let output = std::process::Command::new(&keytool)
        .args([
            "-genkeypair",
            "-v",
            "-keystore",
        ])
        .arg(&keystore_path)
        .args([
            "-alias",
            &alias,
            "-keyalg",
            "RSA",
            "-keysize",
            "4096",
            "-validity",
            &SIGNING_VALIDITY_DAYS.to_string(),
            "-storepass",
            &password,
            "-keypass",
            &password,
            "-dname",
            "CN=rustudio standalone, O=rustudio standalone",
            "-storetype",
            "PKCS12",
        ])
        .output()
        .map_err(|e| format!("running {}: {e}", keytool.display()))?;
    if !output.status.success() || !keystore_path.is_file() {
        return Err(format!(
            "keytool could not generate the Android signing key: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ =
            std::fs::set_permissions(&keystore_path, std::fs::Permissions::from_mode(0o600));
    }
    let info = SigningKeyInfo {
        keystore_path,
        alias,
        store_password: password,
        created_unix: now,
        expires_unix: now + i64::from(SIGNING_VALIDITY_DAYS) * 24 * 60 * 60,
    };
    save_state(dir, &info)?;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 60 * 60;

    #[test]
    fn renewal_decision() {
        let now = 1_800_000_000;
        // Fresh 30-year key: no renewal.
        assert!(!signing_key_needs_renewal(
            now,
            now + i64::from(SIGNING_VALIDITY_DAYS) * DAY
        ));
        // Just outside the one-year window: no renewal yet.
        assert!(!signing_key_needs_renewal(
            now,
            now + RENEWAL_WINDOW_SECS + DAY
        ));
        // Inside the window, at expiry, past expiry, unknown: renew.
        assert!(signing_key_needs_renewal(now, now + RENEWAL_WINDOW_SECS - DAY));
        assert!(signing_key_needs_renewal(now, now));
        assert!(signing_key_needs_renewal(now, now - DAY));
        assert!(signing_key_needs_renewal(now, 0));
    }

    #[test]
    fn missing_keytool_is_a_clear_error_not_a_shared_key() {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-signing-test-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let err = ensure_android_signing_key_at(&dir, now_unix(), None).unwrap_err();
        assert!(err.contains("keytool"), "{err}");
        assert!(err.contains("No shared/default"), "{err}");
        assert!(!dir.join("android-signing.keystore").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_valid_key_is_reused_without_keytool() {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-signing-reuse-{}-{}",
            std::process::id(),
            now_unix()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let keystore = dir.join("android-signing.keystore");
        std::fs::write(&keystore, b"fake keystore").unwrap();
        let now = now_unix();
        let info = SigningKeyInfo {
            keystore_path: keystore,
            alias: "standalone-test".into(),
            store_password: "secret".into(),
            created_unix: now,
            expires_unix: now + 10 * 365 * DAY,
        };
        save_state(&dir, &info).unwrap();
        // No keytool available, but the valid key is reused as-is.
        let loaded = ensure_android_signing_key_at(&dir, now, None).unwrap();
        assert_eq!(loaded, info);
        // Inside the renewal window with no keytool: renewal is
        // attempted and fails clearly instead of reusing the old key.
        let later = info.expires_unix - 30 * DAY;
        let err = ensure_android_signing_key_at(&dir, later, None).unwrap_err();
        assert!(err.contains("keytool"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
