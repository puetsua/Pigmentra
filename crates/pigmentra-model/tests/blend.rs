//! `.blend` 変換ヘルパーの単体・結合試験（実 Blender が無くても引数・探索・失敗・取消・掃除を検証する）。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pigmentra_model::blend::{
    build_blender_args, convert_to_temp_fbx_with_exe, find_blender_in, is_blend_path,
    is_supported_model_path, parse_steam_library_paths,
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
    assert!(args.iter().any(|a| a == "--background"));
    assert!(args.iter().any(|a| a == "--disable-autoexec"));
    assert!(args.iter().any(|a| a == "--factory-startup"));
    assert!(args.windows(2).any(|w| w[0] == "--python-exit-code" && w[1] == "1"));
    let py_idx = args.iter().position(|a| a == "--python").expect("--python flag");
    let script_path = &args[py_idx + 1];
    let script = std::fs::read_to_string(script_path).expect("export script exists");
    assert!(script.contains("open_mainfile"), "script must open mainfile explicitly");
    assert!(script.contains("use_scripts=False"), "script must disable embedded scripts");
    assert!(script.contains("load_ui=False"), "script must disable UI loading");

    let sep = args.iter().position(|a| a == "--").expect("separator");
    assert!(sep + 2 < args.len(), "expected input and output after '--'");
    let in_path = &args[sep + 1];
    let out_path = &args[sep + 2];
    let mode = std::fs::read_to_string(in_path).unwrap_or_default();
    if mode == "fail-stderr" {
        let _ = writeln!(std::io::stderr(), "mock blender stderr boom");
        std::process::exit(2);
    }
    if mode == "fail-stdout" {
        let _ = writeln!(std::io::stdout(), "mock blender stdout boom");
        std::process::exit(2);
    }
    if mode == "fail-long" {
        let prefix = "あ".repeat(1600);
        let _ = writeln!(std::io::stderr(), "{prefix}\n\x1b[31mTAIL_MARKER\x1b[0m\r\nend");
        std::process::exit(2);
    }
    if mode == "sleep" {
        std::thread::sleep(std::time::Duration::from_secs(10));
        return;
    }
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
fn blender_args_pass_paths_after_separator_with_safety_flags() {
    let args = build_blender_args(
        Path::new("-avatar.blend"),
        Path::new("/tmp/export.py"),
        Path::new("/tmp/avatar.fbx"),
    );
    let as_strs: Vec<&str> = args.iter().map(|s| s.to_str().unwrap()).collect();
    assert!(as_strs.contains(&"--background"));
    assert!(as_strs.contains(&"--disable-autoexec"));
    assert!(as_strs.contains(&"--factory-startup"));
    assert!(as_strs.windows(2).any(|w| w == ["--python-exit-code", "1"]));
    let py = as_strs.iter().position(|&s| s == "--python").unwrap();
    assert_eq!(as_strs[py + 1], "/tmp/export.py");
    let sep = as_strs.iter().position(|&s| s == "--").unwrap();
    assert!(py < sep);
    assert_eq!(as_strs[sep + 1], "-avatar.blend");
    assert_eq!(as_strs[sep + 2], "/tmp/avatar.fbx");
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
    let fixed_dir = dir.0.join("fixed");
    std::fs::create_dir_all(&override_dir).unwrap();
    std::fs::create_dir_all(&path_dir).unwrap();
    std::fs::create_dir_all(foundation.join("Blender 3.6")).unwrap();
    std::fs::create_dir_all(foundation.join("Blender 4.2")).unwrap();
    std::fs::create_dir_all(foundation.join("blender 4.10")).unwrap();
    std::fs::create_dir_all(&fixed_dir).unwrap();

    let override_exe = write_fake_exe(&override_dir, exe_name);
    let path_exe = write_fake_exe(&path_dir, exe_name);
    let _v36 = write_fake_exe(&foundation.join("Blender 3.6"), exe_name);
    let _v42 = write_fake_exe(&foundation.join("Blender 4.2"), exe_name);
    let v410 = write_fake_exe(&foundation.join("blender 4.10"), exe_name);
    let fixed_exe = write_fake_exe(&fixed_dir, exe_name);

    // Override wins when it exists.
    assert_eq!(
        find_blender_in(
            Some(override_exe.as_os_str()),
            Some(path_dir.as_os_str()),
            std::slice::from_ref(&foundation)
        ),
        Some(override_exe)
    );

    // Empty override falls through to PATH.
    assert_eq!(
        find_blender_in(
            Some(OsStr::new("")),
            Some(path_dir.as_os_str()),
            std::slice::from_ref(&foundation)
        ),
        Some(path_exe.clone())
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

    // Versioned install roots beat fixed entries and pick highest numeric version (4.10 > 4.2 > 3.6).
    assert_eq!(
        find_blender_in(None, None, &[fixed_exe.clone(), foundation]),
        Some(v410)
    );
    // Fixed entry is returned when no versioned directory matches.
    assert_eq!(
        find_blender_in(None, None, std::slice::from_ref(&fixed_exe)),
        Some(fixed_exe)
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let non_exec_dir = dir.0.join("non-exec");
        std::fs::create_dir_all(&non_exec_dir).unwrap();
        let non_exec = non_exec_dir.join(exe_name);
        std::fs::write(&non_exec, b"not executable").unwrap();
        let mut perms = std::fs::metadata(&non_exec).unwrap().permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&non_exec, perms).unwrap();
        assert_eq!(find_blender_in(Some(non_exec.as_os_str()), None, &[]), None);
    }
}

#[test]
fn convert_handles_success_failures_and_cancel() {
    let dir = TempDir::new("convert");
    let exe = build_fake_blender(&dir.0);
    let input = dir.0.join("avatar.blend");
    let limits = ModelLimits::default();

    let count_blend_temps = || {
        let prefix = format!("pigmentra-blend-{}-", std::process::id());
        std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            .count()
    };
    let temps_before = count_blend_temps();

    // Success (also test leading '-' filename)
    let dash_input = dir.0.join("-dash.blend");
    let out_ok = dir.0.join("ok.fbx");
    std::fs::write(&dash_input, b"ok").unwrap();
    convert_to_temp_fbx_with_exe(&exe, &dash_input, &out_ok, &limits, LoadControl::default())
        .unwrap();
    assert_eq!(std::fs::read(&out_ok).unwrap(), b"FAKE-FBX-DATA");

    // Pre-existing out_fbx is rejected instead of accepted as stale output
    let err =
        convert_to_temp_fbx_with_exe(&exe, &dash_input, &out_ok, &limits, LoadControl::default())
            .unwrap_err();
    assert!(matches!(err, ModelError::Io(_)), "{err:?}");

    // Non-zero exit captures stderr tail
    let out_stderr = dir.0.join("stderr.fbx");
    std::fs::write(&input, b"fail-stderr").unwrap();
    let err =
        convert_to_temp_fbx_with_exe(&exe, &input, &out_stderr, &limits, LoadControl::default())
            .unwrap_err();
    match err {
        ModelError::BlendConvert(msg) => assert!(msg.contains("mock blender stderr boom"), "{msg}"),
        other => panic!("expected BlendConvert, got {other:?}"),
    }

    // Non-zero exit captures stdout tail as well
    let out_stdout = dir.0.join("stdout.fbx");
    std::fs::write(&input, b"fail-stdout").unwrap();
    let err =
        convert_to_temp_fbx_with_exe(&exe, &input, &out_stdout, &limits, LoadControl::default())
            .unwrap_err();
    match err {
        ModelError::BlendConvert(msg) => assert!(msg.contains("mock blender stdout boom"), "{msg}"),
        other => panic!("expected BlendConvert, got {other:?}"),
    }

    // Long multibyte log with ANSI/control chars is sanitized and bounded cleanly
    let out_long = dir.0.join("long.fbx");
    std::fs::write(&input, b"fail-long").unwrap();
    let err =
        convert_to_temp_fbx_with_exe(&exe, &input, &out_long, &limits, LoadControl::default())
            .unwrap_err();
    match err {
        ModelError::BlendConvert(msg) => {
            assert!(msg.contains("TAIL_MARKER end"), "{msg}");
            assert!(
                !msg.contains('\x1b') && !msg.contains('\n') && !msg.contains('\r'),
                "{msg}"
            );
            assert!(!msg.contains('\u{FFFD}'), "invalid UTF-8 boundary: {msg}");
            assert!(msg.chars().count() <= 400, "len={}", msg.chars().count());
        }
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
    let out_limit = dir.0.join("limit.fbx");
    let mut tiny_limits = limits;
    tiny_limits.max_file_bytes = 4;
    let err = convert_to_temp_fbx_with_exe(
        &exe,
        &input,
        &out_limit,
        &tiny_limits,
        LoadControl::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ModelError::FileTooLarge { .. }), "{err:?}");

    // Missing executable maps to BlenderMissing
    let out_missing_exe = dir.0.join("missing-exe.fbx");
    let err = convert_to_temp_fbx_with_exe(
        &dir.0.join("no-such-blender-binary"),
        &input,
        &out_missing_exe,
        &limits,
        LoadControl::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ModelError::BlenderMissing), "{err:?}");

    // Cancellation kills the child process promptly (well before the 10 s sleep)
    let out_cancel = dir.0.join("cancel.fbx");
    std::fs::write(&input, b"sleep").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        cancel_bg.store(true, Ordering::Relaxed);
    });
    let started = Instant::now();
    let err = convert_to_temp_fbx_with_exe(
        &exe,
        &input,
        &out_cancel,
        &limits,
        LoadControl {
            cancel: Some(&cancel),
            progress: None,
        },
    )
    .unwrap_err();
    let elapsed = started.elapsed();
    stopper.join().unwrap();
    assert!(matches!(err, ModelError::Cancelled), "{err:?}");
    assert!(
        elapsed < Duration::from_secs(3),
        "cancellation took too long: {elapsed:?}"
    );

    // Every path cleans up its TempDir.
    assert_eq!(count_blend_temps(), temps_before);
}

#[test]
fn parse_steam_library_paths_extracts_and_unescapes_paths() {
    let vdf = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"D:\\Program Files (x86)\\Steam"
		"label"		"Main"
	}
	"1"
	{
		"path"		"C:\\SteamLibrary"
		"apps"
		{
			"365670"		"123456"
		}
	}
	"2"
	{
		// "path"	"E:\\IgnoredComment"
		"other"		"path"
		"PATH"		"c:\\steamlibrary"
		"path"		""
		"path"		"   "
		"path"		"F:\\ゲーム\\SteamLibrary"
		"path"		"G:\\Quotes\\\"Lib"
		"path"		"H:\SingleBackslash"
		"path"		"I:\\Unterminated
		"path"		"J:\\Trailing\\
	}
}
"#;
    assert_eq!(
        parse_steam_library_paths(vdf),
        vec![
            PathBuf::from(r"D:\Program Files (x86)\Steam"),
            PathBuf::from(r"C:\SteamLibrary"),
            PathBuf::from(r"F:\ゲーム\SteamLibrary"),
            PathBuf::from(r#"G:\Quotes\"Lib"#),
            PathBuf::from(r"H:\SingleBackslash"),
        ]
    );
}
