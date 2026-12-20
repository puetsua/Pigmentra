//! `.blend` 変換ヘルパーの単体・結合試験（実 Blender が無くても引数・探索・失敗・取消を検証する）。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pigmentra_model::blend::{
    build_blender_args, convert_to_temp_fbx_with_exe, find_blender_in, is_blend_path,
    is_supported_model_path,
};
use pigmentra_model::{LoadControl, ModelError, ModelLimits};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pigmentra-model-test-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_fake_exe(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, b"fake").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }
    path
}

fn build_fake_blender(dir: &Path) -> PathBuf {
    let src = dir.join("fake_blender.rs");
    let exe = dir.join(if cfg!(windows) {
        "fake_blender.exe"
    } else {
        "fake_blender"
    });
    std::fs::write(
        &src,
        r#"
use std::io::Write;
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let autoexec = args.iter().position(|a| a == "--disable-autoexec").expect("autoexec flag");
    let blend_pos = args.iter().position(|a| a.ends_with(".blend")).expect("blend arg");
    assert!(autoexec < blend_pos, "--disable-autoexec must precede input .blend");
    assert!(args.iter().any(|a| a == "--background"));
    assert!(args.iter().any(|a| a == "--factory-startup"));
    assert!(args.windows(2).any(|w| w[0] == "--python-exit-code" && w[1] == "1"));
    let mode = std::fs::read_to_string(&args[blend_pos]).unwrap_or_default();
    if mode == "fail" {
        let _ = writeln!(std::io::stderr(), "mock blender boom");
        std::process::exit(2);
    }
    if mode == "sleep" {
        std::thread::sleep(std::time::Duration::from_secs(10));
        return;
    }
    let sep = args.iter().position(|a| a == "--").expect("separator");
    let out_path = &args[sep + 1];
    if mode == "no-output" {
        return;
    }
    if mode == "empty-output" {
        std::fs::write(out_path, b"").unwrap();
        return;
    }
    std::fs::write(out_path, b"FAKE-FBX-DATA").unwrap();
}
"#,
    )
    .unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = Command::new(rustc)
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .status()
        .expect("run rustc to build fake blender");
    assert!(status.success(), "rustc failed: {status}");
    exe
}

#[test]
fn extension_checks_are_case_insensitive() {
    assert!(is_blend_path(Path::new("character.blend")));
    assert!(is_blend_path(Path::new("CHARACTER.BLEND")));
    assert!(!is_blend_path(Path::new("character.fbx")));
    assert!(!is_blend_path(Path::new("character")));

    assert!(is_supported_model_path(Path::new("a.fbx")));
    assert!(is_supported_model_path(Path::new("a.FBX")));
    assert!(is_supported_model_path(Path::new("a.blend")));
    assert!(is_supported_model_path(Path::new("a.BLEND")));
    assert!(!is_supported_model_path(Path::new("a.obj")));
}

#[test]
fn blender_args_place_disable_autoexec_before_input_blend() {
    let args = build_blender_args(
        Path::new("/models/avatar.blend"),
        Path::new("/tmp/export.py"),
        Path::new("/tmp/avatar.fbx"),
    );
    let as_strs: Vec<&str> = args.iter().map(|s| s.to_str().unwrap()).collect();
    let autoexec = as_strs
        .iter()
        .position(|&s| s == "--disable-autoexec")
        .unwrap();
    let input = as_strs
        .iter()
        .position(|&s| s == "/models/avatar.blend")
        .unwrap();
    let sep = as_strs.iter().position(|&s| s == "--").unwrap();
    assert!(autoexec < input);
    assert_eq!(as_strs[sep + 1], "/tmp/avatar.fbx");
}

#[test]
fn find_blender_prefers_override_then_path_then_newest_version() {
    let dir = TempDir::new("find");
    let exe_name = if cfg!(windows) {
        "blender.exe"
    } else {
        "blender"
    };

    let override_dir = dir.0.join("override");
    let path_dir = dir.0.join("bin");
    let foundation = dir.0.join("Blender Foundation");
    std::fs::create_dir_all(&override_dir).unwrap();
    std::fs::create_dir_all(&path_dir).unwrap();
    std::fs::create_dir_all(foundation.join("Blender 3.6")).unwrap();
    std::fs::create_dir_all(foundation.join("Blender 4.2")).unwrap();
    std::fs::create_dir_all(foundation.join("Blender 4.10")).unwrap();

    let override_exe = write_fake_exe(&override_dir, exe_name);
    let path_exe = write_fake_exe(&path_dir, exe_name);
    let _v36 = write_fake_exe(&foundation.join("Blender 3.6"), exe_name);
    let _v42 = write_fake_exe(&foundation.join("Blender 4.2"), exe_name);
    let v410 = write_fake_exe(&foundation.join("Blender 4.10"), exe_name);

    // Override wins when it exists.
    assert_eq!(
        find_blender_in(
            Some(override_exe.as_os_str()),
            Some(path_dir.as_os_str()),
            std::slice::from_ref(&foundation)
        ),
        Some(override_exe)
    );

    // Missing override does not silently fall back.
    assert_eq!(
        find_blender_in(
            Some(OsStr::new("missing-blender-exe")),
            Some(path_dir.as_os_str()),
            std::slice::from_ref(&foundation)
        ),
        None
    );

    // PATH wins when no override is set.
    assert_eq!(
        find_blender_in(
            None,
            Some(path_dir.as_os_str()),
            std::slice::from_ref(&foundation)
        ),
        Some(path_exe)
    );

    // Install roots pick highest numeric version (4.10 > 4.2 > 3.6).
    assert_eq!(find_blender_in(None, None, &[foundation]), Some(v410));
}

#[test]
fn convert_handles_success_failures_and_cancel() {
    let dir = TempDir::new("convert");
    let exe = build_fake_blender(&dir.0);
    let input = dir.0.join("avatar.blend");
    let out_fbx = dir.0.join("avatar.fbx");
    std::fs::write(&input, b"dummy blend").unwrap();
    let limits = ModelLimits::default();

    // Success
    std::fs::write(&input, b"ok").unwrap();
    convert_to_temp_fbx_with_exe(&exe, &input, &out_fbx, &limits, LoadControl::default()).unwrap();
    assert_eq!(std::fs::read(&out_fbx).unwrap(), b"FAKE-FBX-DATA");

    // Non-zero exit captures stderr tail
    std::fs::write(&input, b"fail").unwrap();
    let err = convert_to_temp_fbx_with_exe(&exe, &input, &out_fbx, &limits, LoadControl::default())
        .unwrap_err();
    match err {
        ModelError::BlendConvert(msg) => assert!(msg.contains("mock blender boom"), "{msg}"),
        other => panic!("expected BlendConvert, got {other:?}"),
    }

    // Zero exit without producing output file
    let missing_out = dir.0.join("missing.fbx");
    std::fs::write(&input, b"no-output").unwrap();
    let err =
        convert_to_temp_fbx_with_exe(&exe, &input, &missing_out, &limits, LoadControl::default())
            .unwrap_err();
    assert!(matches!(err, ModelError::BlendConvert(_)), "{err:?}");

    // Zero exit producing empty file
    let empty_out = dir.0.join("empty.fbx");
    std::fs::write(&input, b"empty-output").unwrap();
    let err =
        convert_to_temp_fbx_with_exe(&exe, &input, &empty_out, &limits, LoadControl::default())
            .unwrap_err();
    assert!(matches!(err, ModelError::BlendConvert(_)), "{err:?}");

    // File size limit enforced before launching Blender
    let mut tiny_limits = limits;
    tiny_limits.max_file_bytes = 4;
    let err =
        convert_to_temp_fbx_with_exe(&exe, &input, &out_fbx, &tiny_limits, LoadControl::default())
            .unwrap_err();
    assert!(matches!(err, ModelError::FileTooLarge { .. }), "{err:?}");

    // Cancellation stops the child process quickly
    std::fs::write(&input, b"sleep").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        cancel_bg.store(true, Ordering::Relaxed);
    });
    let err = convert_to_temp_fbx_with_exe(
        &exe,
        &input,
        &out_fbx,
        &limits,
        LoadControl {
            cancel: Some(&cancel),
            progress: None,
        },
    )
    .unwrap_err();
    stopper.join().unwrap();
    assert!(matches!(err, ModelError::Cancelled), "{err:?}");
}
