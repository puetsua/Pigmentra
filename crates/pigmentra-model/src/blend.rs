//! Blender（`.blend`）ファイルを、インストール済みの Blender を裏で起動して一時 FBX に変換してから読む（Unity と同じ方式）。
//!
//! - セキュリティ: `--disable-autoexec` を渡しつつ、入力 `.blend` と出力 `.fbx` はどちらも `--` の**後ろ**へ置き、スクリプト内で
//!   `bpy.ops.wm.open_mainfile(..., load_ui=False, use_scripts=False)` を呼ぶ。壊れた `.blend` で Blender が既定のキューブへ
//!   黙ってフォールバックして終了コード 0 を返す問題や、`-` 始まりの相対パスがオプション扱いされる問題を防ぐ。
//! - 安定性: `--factory-startup` と `--python-exit-code 1` で、利用者のアドオンや既定のシーン設定に左右されず、失敗を確実に返す。
//! - 掃除: 変換スクリプト・一時 FBX・stdout/stderr のログはランダム名の一時フォルダに置き、`TempDir` の `Drop` で必ず消す。元の `.blend` は書き換えない。
//! - 進み具合と取消: 変換中も `LoadControl::cancel` を 50 ms ごとに確認し、取り消されたら子プロセスを止めて `ModelError::Cancelled` を返す。
//! - Blender の探索: `PIGMENTRA_BLENDER`（設定されていればそれだけを使う）→ `PATH` → OS の一般的なインストール先（Blender の新しい版を優先）。

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::fbx::{load_fbx_with, Gate, LoadControl, LoadedModel, ModelError, ModelLimits};

/// Blender のバックグラウンド変換が全体の進み具合に占める割合（残りは FBX の読み込み）。
const CONVERT_SHARE: f32 = 0.35;

/// 子プロセスの終了・取消の旗を見回る間隔。
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// 失敗時に stdout/stderr のログから拾う末尾の最大バイト数。
const MAX_LOG_TAIL_BYTES: u64 = 4096;

/// 失敗の理由として添える文字数の上限（ログが長大でも UI を壊さない）。
const MAX_LOG_CHARS: usize = 400;

/// Blender の中で `.blend` を開いて FBX を書き出すスクリプト（引数は `-- <in.blend> <out.fbx>`）。
const EXPORT_SCRIPT: &str = r#"import sys
import bpy

argv = sys.argv
if "--" not in argv:
    raise SystemExit("missing '--' separator before model paths")
sep = argv.index("--")
if sep + 2 >= len(argv):
    raise SystemExit("missing input .blend or output .fbx path after '--'")
in_path = argv[sep + 1]
out_path = argv[sep + 2]

bpy.ops.wm.open_mainfile(filepath=in_path, load_ui=False, use_scripts=False)
bpy.ops.export_scene.fbx(
    filepath=out_path,
    use_selection=False,
    object_types={"EMPTY", "ARMATURE", "MESH"},
    use_mesh_modifiers=True,
    mesh_smooth_type="FACE",
    add_leaf_bones=False,
    bake_anim=True,
    bake_anim_use_all_actions=True,
    axis_forward="-Z",
    axis_up="Y",
    apply_scale_options="FBX_SCALE_ALL",
    path_mode="STRIP",
)
"#;

/// パスが `.blend` ファイルか（大文字・小文字を区別しない）。
pub fn is_blend_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("blend"))
}

/// パスがこのクレートで読める 3D モデル（`.fbx` または `.blend`）か（大文字・小文字を区別しない）。
pub fn is_supported_model_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("fbx") || e.eq_ignore_ascii_case("blend"))
}

/// 拡張子で `.fbx` と `.blend` を見分けてモデルを読む。
pub fn load_model(path: &Path, limits: &ModelLimits) -> Result<LoadedModel, ModelError> {
    load_model_with(path, limits, LoadControl::default())
}

/// `load_model` の、取り消しと進み具合の知らせつきのもの。
pub fn load_model_with(
    path: &Path,
    limits: &ModelLimits,
    control: LoadControl<'_>,
) -> Result<LoadedModel, ModelError> {
    if !is_blend_path(path) {
        return load_fbx_with(path, limits, control);
    }
    let gate = Gate::new(control);
    let temp = convert_to_temp_fbx(path, limits, &gate)?;
    let outer_progress = control.progress;
    let mapped = |fraction: f32| {
        if let Some(cb) = outer_progress {
            cb(CONVERT_SHARE + fraction.clamp(0.0, 1.0) * (1.0 - CONVERT_SHARE));
        }
    };
    load_fbx_with(
        temp.fbx_path(),
        limits,
        LoadControl {
            cancel: control.cancel,
            progress: Some(&mapped),
        },
    )
}

/// 変換済みの FBX を抱える一時フォルダ（`Drop` で丸ごと消す）。
pub(crate) struct TempBlendFbx {
    _dir: TempDir,
    fbx: PathBuf,
}

impl TempBlendFbx {
    pub(crate) fn fbx_path(&self) -> &Path {
        &self.fbx
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn create(prefix: &str) -> Result<TempDir, ModelError> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..32 {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u32(pid);
            hasher.write_u64(n);
            let rand = hasher.finish();
            let dir = base.join(format!("{prefix}-{pid}-{rand:016x}-{n}"));
            let created = {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    std::fs::DirBuilder::new().mode(0o700).create(&dir)
                }
                #[cfg(not(unix))]
                {
                    std::fs::create_dir(&dir)
                }
            };
            match created {
                Ok(()) => return Ok(TempDir(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(ModelError::Io(e.to_string())),
            }
        }
        Err(ModelError::Io(
            "failed to create temporary directory".into(),
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 元の `.blend` を一時フォルダの `<stem>.fbx` に変換する（`Rig` の名前が元のファイル名になる）。
pub(crate) fn convert_to_temp_fbx(
    input: &Path,
    limits: &ModelLimits,
    gate: &Gate<'_>,
) -> Result<TempBlendFbx, ModelError> {
    gate.check()?;
    gate.report(0.0);
    let blender = find_blender().ok_or(ModelError::BlenderMissing)?;
    convert_to_temp_fbx_with(&blender, input, limits, gate)
}

/// 使う Blender 実行ファイルを指定して変換する（`out_fbx` はまだ存在しないパスを渡す。試験からも直接呼ぶ）。
pub fn convert_to_temp_fbx_with_exe(
    blender: &Path,
    input: &Path,
    out_fbx: &Path,
    limits: &ModelLimits,
    control: LoadControl<'_>,
) -> Result<(), ModelError> {
    let gate = Gate::new(control);
    let temp = TempDir::create("pigmentra-blend")?;
    run_blender_export(blender, input, out_fbx, temp.path(), limits, &gate)
}

fn convert_to_temp_fbx_with(
    blender: &Path,
    input: &Path,
    limits: &ModelLimits,
    gate: &Gate<'_>,
) -> Result<TempBlendFbx, ModelError> {
    let temp = TempDir::create("pigmentra-blend")?;
    let stem = safe_stem(input);
    let out_fbx = temp.path().join(format!("{stem}.fbx"));
    run_blender_export(blender, input, &out_fbx, temp.path(), limits, gate)?;
    Ok(TempBlendFbx {
        _dir: temp,
        fbx: out_fbx,
    })
}

fn safe_stem(path: &Path) -> String {
    let raw = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | '\0'))
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ']);
    if trimmed.is_empty() {
        "model".into()
    } else {
        trimmed.to_owned()
    }
}

/// Blender CLI の引数を組み立てる（`--disable-autoexec` を渡し、入力・出力パスは `--` の後ろへ置く）。
pub fn build_blender_args(input: &Path, script: &Path, out_fbx: &Path) -> Vec<std::ffi::OsString> {
    vec![
        "--background".into(),
        "--disable-autoexec".into(),
        "--factory-startup".into(),
        "--python-exit-code".into(),
        "1".into(),
        "--python".into(),
        script.as_os_str().to_owned(),
        "--".into(),
        input.as_os_str().to_owned(),
        out_fbx.as_os_str().to_owned(),
    ]
}

fn run_blender_export(
    blender: &Path,
    input: &Path,
    out_fbx: &Path,
    work_dir: &Path,
    limits: &ModelLimits,
    gate: &Gate<'_>,
) -> Result<(), ModelError> {
    gate.check()?;
    let meta = std::fs::metadata(input).map_err(|e| ModelError::Io(e.to_string()))?;
    if !meta.is_file() {
        return Err(ModelError::Io("input path is not a file".into()));
    }
    if meta.len() > limits.max_file_bytes {
        return Err(ModelError::FileTooLarge {
            bytes: meta.len(),
            limit: limits.max_file_bytes,
        });
    }
    if std::fs::symlink_metadata(out_fbx).is_ok() {
        return Err(ModelError::Io("output FBX path already exists".into()));
    }
    let abs_input = std::path::absolute(input).unwrap_or_else(|_| input.to_path_buf());

    let script = work_dir.join("export_fbx.py");
    std::fs::write(&script, EXPORT_SCRIPT.as_bytes()).map_err(|e| ModelError::Io(e.to_string()))?;
    let log_path = work_dir.join("blender.log");
    let log_file = std::fs::File::create(&log_path).map_err(|e| ModelError::Io(e.to_string()))?;
    let stdout_file = log_file
        .try_clone()
        .map_err(|e| ModelError::Io(e.to_string()))?;

    let mut cmd = Command::new(blender);
    cmd.args(build_blender_args(&abs_input, &script, out_fbx))
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(log_file));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    gate.report(0.05);
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ModelError::BlenderMissing
        } else {
            ModelError::BlendConvert(e.to_string())
        }
    })?;

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if gate.check().is_err() {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ModelError::Cancelled);
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ModelError::BlendConvert(e.to_string()));
            }
        }
    };

    if !status.success() {
        let tail = read_log_tail(&log_path);
        let detail = if tail.is_empty() {
            format!("Blender exited with status {status}")
        } else {
            tail
        };
        return Err(ModelError::BlendConvert(detail));
    }

    let out_meta = std::fs::metadata(out_fbx).map_err(|_| {
        let tail = read_log_tail(&log_path);
        ModelError::BlendConvert(if tail.is_empty() {
            "Blender did not produce an FBX file".into()
        } else {
            tail
        })
    })?;
    if !out_meta.is_file() || out_meta.len() == 0 {
        return Err(ModelError::BlendConvert(
            "Blender produced an empty FBX file".into(),
        ));
    }
    gate.report(CONVERT_SHARE);
    Ok(())
}

fn read_log_tail(path: &Path) -> String {
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return String::new();
    };
    let truncated = len > MAX_LOG_TAIL_BYTES;
    if truncated {
        use std::io::Seek;
        let _ = file.seek(std::io::SeekFrom::Start(len - MAX_LOG_TAIL_BYTES));
    }
    let mut buf = Vec::new();
    let _ = file.take(MAX_LOG_TAIL_BYTES).read_to_end(&mut buf);
    let mut start = 0usize;
    if truncated {
        while start < buf.len() && start < 3 && (buf[start] & 0xC0) == 0x80 {
            start += 1;
        }
    }
    let text = String::from_utf8_lossy(&buf[start..]);
    let cleaned = sanitize_log_text(&text);
    if cleaned.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = cleaned.chars().collect();
    if chars.len() > MAX_LOG_CHARS {
        chars[chars.len() - MAX_LOG_CHARS..].iter().collect()
    } else {
        cleaned
    }
}

fn sanitize_log_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    let mut pending_space = false;
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for esc in chars.by_ref() {
                    if ('@'..='~').contains(&esc) {
                        break;
                    }
                }
            }
            continue;
        }
        if c.is_control() || c.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(c);
    }
    out
}

/// インストール済みの Blender 実行ファイルを探す。
pub fn find_blender() -> Option<PathBuf> {
    let override_path = std::env::var_os("PIGMENTRA_BLENDER");
    let path_var = std::env::var_os("PATH");
    if override_path.as_deref().is_some_and(|v| !v.is_empty()) {
        return find_blender_in(override_path.as_deref(), path_var.as_deref(), &[]);
    }
    if let Some(found) = find_blender_in(None, path_var.as_deref(), &[]) {
        return Some(found);
    }
    let roots = default_search_roots();
    find_blender_in(None, None, &roots)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// `find_blender` の探索部分を切り出したもの（試験が環境変数に依存せず確かめられる）。
pub fn find_blender_in(
    override_path: Option<&std::ffi::OsStr>,
    path_var: Option<&std::ffi::OsStr>,
    install_roots: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(raw) = override_path.filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(raw);
        return is_executable_file(&candidate).then_some(candidate);
    }

    let names: &[&str] = if cfg!(windows) {
        &["blender.exe", "blender"]
    } else {
        &["blender"]
    };
    if let Some(paths) = path_var {
        for dir in std::env::split_paths(paths) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            for name in names {
                let candidate = dir.join(name);
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }

    let mut versioned: Vec<(Vec<u32>, PathBuf)> = Vec::new();
    let mut fixed: Vec<PathBuf> = Vec::new();
    for root in install_roots {
        if is_executable_file(root) {
            fixed.push(root.clone());
            continue;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            let prefix_matches = dir_name
                .as_bytes()
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"blender "));
            if prefix_matches {
                let rest = &dir_name[8..];
                let exe = path.join(if cfg!(windows) {
                    "blender.exe"
                } else {
                    "blender"
                });
                if is_executable_file(&exe) {
                    versioned.push((parse_version(rest), exe));
                }
            }
        }
    }
    versioned.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    versioned.into_iter().map(|(_, p)| p).chain(fixed).next()
}

fn parse_version(s: &str) -> Vec<u32> {
    s.split('.')
        .map(|part| {
            part.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse::<u32>()
                .unwrap_or(0)
        })
        .collect()
}

/// Steam の `libraryfolders.vdf` から各ライブラリの `"path"` を取り出す。
/// 行単位で最初の 2 つの引用文字列を読み、`"path"` キー（大文字小文字を区別しない）の値だけを返す。
pub fn parse_steam_library_paths(vdf: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::<String>::new();
    for line in vdf.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        let mut chars = trimmed.chars().peekable();
        let Some(key) = read_vdf_quoted(&mut chars) else {
            continue;
        };
        if !key.eq_ignore_ascii_case("path") {
            continue;
        }
        let Some(value) = read_vdf_quoted(&mut chars) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() || !seen.insert(value.to_lowercase()) {
            continue;
        }
        out.push(PathBuf::from(value));
    }
    out
}

fn read_vdf_quoted<I: Iterator<Item = char>>(chars: &mut std::iter::Peekable<I>) -> Option<String> {
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
        } else {
            break;
        }
    }
    if chars.next()? != '"' {
        return None;
    }
    let mut s = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(s),
            '\\' => match chars.next() {
                Some('\\') => s.push('\\'),
                Some('"') => s.push('"'),
                Some(other) => {
                    s.push('\\');
                    s.push(other);
                }
                None => break,
            },
            other => s.push(other),
        }
    }
    None
}

#[cfg(windows)]
fn fixed_drive_roots() -> Vec<PathBuf> {
    const DRIVE_FIXED: u32 = 3;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
    }
    let mut drives = Vec::new();
    // SAFETY: GetLogicalDrives takes no arguments and returns a drive bitmask.
    let mask = unsafe { GetLogicalDrives() };
    for idx in 2u32..26u32 {
        if (mask & (1 << idx)) == 0 {
            continue;
        }
        let letter = (b'A' + idx as u8) as char;
        let root_utf16: [u16; 4] = [letter as u16, b':' as u16, b'\\' as u16, 0];
        // SAFETY: root_utf16 is a valid NUL-terminated UTF-16 root path on the stack.
        if unsafe { GetDriveTypeW(root_utf16.as_ptr()) } == DRIVE_FIXED {
            drives.push(PathBuf::from(format!("{letter}:\\")));
        }
    }
    drives
}

#[cfg(windows)]
fn push_unique_path(
    list: &mut Vec<PathBuf>,
    seen: &mut std::collections::HashSet<String>,
    path: PathBuf,
) {
    let key = path.to_string_lossy().to_lowercase();
    if seen.insert(key) {
        list.push(path);
    }
}

#[cfg(windows)]
fn read_vdf_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

#[cfg(windows)]
fn steam_blender_candidates() -> Vec<PathBuf> {
    const MAX_VDF_BYTES: u64 = 1024 * 1024;
    let mut steam_roots = Vec::new();
    let mut steam_seen = std::collections::HashSet::new();
    if let Some(pf86) = std::env::var_os("ProgramFiles(x86)") {
        push_unique_path(
            &mut steam_roots,
            &mut steam_seen,
            PathBuf::from(pf86).join("Steam"),
        );
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        push_unique_path(
            &mut steam_roots,
            &mut steam_seen,
            PathBuf::from(pf).join("Steam"),
        );
    }
    for drive in fixed_drive_roots() {
        push_unique_path(
            &mut steam_roots,
            &mut steam_seen,
            drive.join("Program Files (x86)").join("Steam"),
        );
        push_unique_path(
            &mut steam_roots,
            &mut steam_seen,
            drive.join("Program Files").join("Steam"),
        );
        push_unique_path(&mut steam_roots, &mut steam_seen, drive.join("Steam"));
        push_unique_path(
            &mut steam_roots,
            &mut steam_seen,
            drive.join("SteamLibrary"),
        );
    }

    let mut libraries = Vec::new();
    let mut lib_seen = std::collections::HashSet::new();
    for root in steam_roots {
        push_unique_path(&mut libraries, &mut lib_seen, root.clone());
        let vdf_path = root.join("steamapps").join("libraryfolders.vdf");
        if let Some(text) = read_vdf_bounded(&vdf_path, MAX_VDF_BYTES) {
            for lib in parse_steam_library_paths(&text) {
                if lib.is_absolute() {
                    push_unique_path(&mut libraries, &mut lib_seen, lib);
                }
            }
        }
    }

    let mut exes = Vec::new();
    let mut exe_seen = std::collections::HashSet::new();
    for lib in libraries {
        push_unique_path(
            &mut exes,
            &mut exe_seen,
            lib.join("steamapps")
                .join("common")
                .join("Blender")
                .join("blender.exe"),
        );
    }
    exes
}

fn default_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            roots.push(PathBuf::from(pf).join("Blender Foundation"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            roots.push(
                PathBuf::from(local)
                    .join("Programs")
                    .join("Blender Foundation"),
            );
        }
        roots.extend(steam_blender_candidates());
    }
    #[cfg(target_os = "macos")]
    {
        roots.push(PathBuf::from(
            "/Applications/Blender.app/Contents/MacOS/Blender",
        ));
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Applications/Blender.app/Contents/MacOS/Blender"));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        roots.push(PathBuf::from("/usr/bin/blender"));
        roots.push(PathBuf::from("/usr/local/bin/blender"));
        roots.push(PathBuf::from("/snap/bin/blender"));
    }
    roots
}
