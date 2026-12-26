//! Engine-data unpack gating: skips the every-launch `engine-data.zip` recopy
//! when the destination is complete and matches this APK's `versionCode`.
//! The copy path is atomic (`.partial` + rename), so an existing destination
//! zip always implies a complete copy.
use std::io::Read;
use std::path::Path;

/// The destination file inside the app's home directory.
const ZIP_FILE: &str = "engine-data.zip";
/// The versionCode stamp written after a successful copy.
const STAMP_FILE: &str = "engine-data.stamp";

/// What one process start should do with the bundled engine data.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EngineDataPlan {
    /// The destination is missing, unreadable, or stamped for another APK: recopy.
    Recopy,
    /// A complete destination zip exists and its stamp matches this APK: keep it.
    Keep,
}

/// Recopy unless the destination zip exists AND its stamp matches `version_code`.
/// A `None` version code (JNI unavailable) always recopies, matching the old
/// unconditional behavior.
pub(crate) fn plan(version_code: Option<i64>, home: &Path) -> EngineDataPlan {
    let Some(code) = version_code else {
        return EngineDataPlan::Recopy;
    };
    if !home.join(ZIP_FILE).is_file() {
        return EngineDataPlan::Recopy;
    }
    match read_stamp(&home.join(STAMP_FILE)) {
        Some(stored) if stored == code => EngineDataPlan::Keep,
        _ => EngineDataPlan::Recopy,
    }
}

/// The stamp file's stored versionCode, if it holds a parseable one.
fn read_stamp(stamp: &Path) -> Option<i64> {
    std::fs::read_to_string(stamp).ok()?.trim().parse().ok()
}

/// Copies `data` into `home/engine-data.zip` unless `plan` says it is current,
/// then stamps the copy with `version_code` (after the rename, so a crash
/// between them leaves no stamp and the next start recopies). Copy failure is
/// left to the caller to log; the launcher self-heals without the zip.
pub(crate) fn unpack(
    data: &mut impl Read,
    home: &Path,
    version_code: Option<i64>,
) -> std::io::Result<()> {
    if plan(version_code, home) == EngineDataPlan::Keep {
        return Ok(());
    }
    let zip = home.join(ZIP_FILE);
    let mut file = std::fs::File::create(home.join("engine-data.partial"))?;
    std::io::copy(data, &mut file)?;
    drop(file);
    std::fs::rename(home.join("engine-data.partial"), &zip)?;
    if let Some(code) = version_code {
        std::fs::write(home.join(STAMP_FILE), format!("{code}\n"))?;
    }
    Ok(())
}

/// The running APK's `versionCode` via PackageManager. `None` when JNI is
/// unavailable or the package query fails; callers then always recopy.
#[cfg(target_os = "android")]
pub(crate) fn version_code() -> Option<i64> {
    use jni::objects::JValue;
    crate::platform::with_context(|env, activity| {
        let package_manager = env
            .call_method(
                activity,
                "getPackageManager",
                "()Landroid/content/pm/PackageManager;",
                &[],
            )?
            .l()?;
        let package_name = env
            .call_method(activity, "getPackageName", "()Ljava/lang/String;", &[])?
            .l()?;
        let package_info = env
            .call_method(
                &package_manager,
                "getPackageInfo",
                "(Ljava/lang/String;I)Landroid/content/pm/PackageInfo;",
                &[JValue::Object(&package_name), JValue::Int(0)],
            )?
            .l()?;
        // getLongVersionCode() is API 28+; the app's minSdk is 28.
        Ok(env
            .call_method(&package_info, "getLongVersionCode", "()J", &[])?
            .j()?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempHome(std::path::PathBuf);

    impl TempHome {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "horizon-engine-data-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).expect("create temp home");
            Self(dir)
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn zip(home: &Path) -> std::path::PathBuf {
        home.join(ZIP_FILE)
    }

    #[test]
    fn missing_destination_recopies_even_with_a_matching_stamp() {
        let home = TempHome::new("no-dest");
        std::fs::write(home.0.join(STAMP_FILE), "42\n").unwrap();
        assert_eq!(plan(Some(42), &home.0), EngineDataPlan::Recopy);
    }

    #[test]
    fn a_matching_stamp_keeps_the_copy() {
        let home = TempHome::new("match");
        std::fs::write(zip(&home.0), b"data").unwrap();
        std::fs::write(home.0.join(STAMP_FILE), "42\n").unwrap();
        assert_eq!(plan(Some(42), &home.0), EngineDataPlan::Keep);
    }

    #[test]
    fn a_stale_stamp_after_an_apk_update_recopies() {
        let home = TempHome::new("stale");
        std::fs::write(zip(&home.0), b"old").unwrap();
        std::fs::write(home.0.join(STAMP_FILE), "41\n").unwrap();
        assert_eq!(plan(Some(42), &home.0), EngineDataPlan::Recopy);
    }

    #[test]
    fn first_run_without_a_stamp_recopies_and_writes_it() {
        let home = TempHome::new("first-run");
        assert_eq!(plan(Some(42), &home.0), EngineDataPlan::Recopy);
        unpack(
            &mut std::io::Cursor::new(b"payload".to_vec()),
            &home.0,
            Some(42),
        )
        .expect("first unpack succeeds");
        assert_eq!(std::fs::read(zip(&home.0)).unwrap(), b"payload");
        assert_eq!(read_stamp(&home.0.join(STAMP_FILE)), Some(42));
        // And the stamped second start keeps the copy without reading the source.
        let mut source = std::io::Cursor::new(b"payload".to_vec());
        unpack(&mut source, &home.0, Some(42)).expect("second unpack succeeds");
        assert_eq!(source.position(), 0, "the second start must not recopy");
    }

    #[test]
    fn a_corrupt_stamp_recopies_instead_of_trusting_the_destination() {
        let home = TempHome::new("corrupt-stamp");
        std::fs::write(zip(&home.0), b"data").unwrap();
        std::fs::write(home.0.join(STAMP_FILE), "not-a-number").unwrap();
        assert_eq!(plan(Some(42), &home.0), EngineDataPlan::Recopy);
    }

    #[test]
    fn an_unavailable_version_code_recopies_like_the_old_unconditional_copy() {
        let home = TempHome::new("no-jni");
        std::fs::write(zip(&home.0), b"data").unwrap();
        std::fs::write(home.0.join(STAMP_FILE), "42\n").unwrap();
        assert_eq!(plan(None, &home.0), EngineDataPlan::Recopy);
    }

    #[test]
    fn a_failed_copy_leaves_no_stamp_so_the_next_start_recopies() {
        let home = TempHome::new("failed-copy");
        // A directory where the .partial file must go makes File::create fail.
        std::fs::create_dir_all(home.0.join("engine-data.partial")).unwrap();
        unpack(
            &mut std::io::Cursor::new(b"payload".to_vec()),
            &home.0,
            Some(42),
        )
        .expect_err("the copy fails");
        assert!(!home.0.join(STAMP_FILE).exists());
        assert_eq!(plan(Some(42), &home.0), EngineDataPlan::Recopy);
    }
}
