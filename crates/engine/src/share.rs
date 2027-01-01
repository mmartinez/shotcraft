//! Operations shared by every window: clipboard, saving, uploading and launching other modes.

use std::borrow::Cow;
use std::io::{BufRead, Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use image::RgbaImage;

use crate::config::{ExportFormat, Settings, run_dir};
use crate::{Error, Result};

/// Carries a notification body to the `notify` helper. Other users can list command lines on most
/// systems, but not another user's environment, and a body can be recognized text or a share link.
pub const NOTIFY_BODY_ENV: &str = "SHOTCRAFT_NOTIFY_BODY";

fn this_app() -> Command {
    Command::new(std::env::current_exe().map(installed_path).unwrap_or_else(|_| PathBuf::from("shotcraft")))
}

/// Linux names a running binary that has since been replaced (an update, a rebuild) `<path> (deleted)`;
/// launch the file now at that path rather than fail until the daemon restarts.
pub(crate) fn installed_path(exe: PathBuf) -> PathBuf {
    match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(path) if cfg!(target_os = "linux") => PathBuf::from(path),
        _ => exe,
    }
}

/// Makes an AppImage unpack itself, for systems without FUSE.
pub(crate) const UNPACK: &str = "--appimage-extract-and-run";

/// The program that others can start later, also after an update, and whether it needs `UNPACK`.
pub(crate) fn lasting_program() -> Result<(PathBuf, bool)> {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    Ok(start_command(installed_path(std::env::current_exe()?), var("APPDIR"), var("APPIMAGE")))
}

/// The program to start, and whether it is an AppImage that has to unpack itself. An AppImage runs from a
/// temporary `$APPDIR` that is gone at the next login, so it is the file itself that has to start. Another app's
/// AppImage may have started us, so the variables count only when we run from that folder.
fn start_command(exe: PathBuf, appdir: Option<PathBuf>, appimage: Option<PathBuf>) -> (PathBuf, bool) {
    match (appdir, appimage) {
        (Some(dir), Some(file)) if exe.starts_with(&dir) => {
            let unpacked = dir.file_name().is_some_and(|name| name.to_string_lossy().starts_with("appimage_extracted_"));
            (file, unpacked)
        }
        _ => (exe, false),
    }
}

/// Start a child without waiting for it. It gets none of our standard streams: a child that outlives us
/// (the clipboard owner, a window) would otherwise hold the caller's pipes open, and a caller reading
/// them (an MCP host, `shotcraft … 2>&1 | cat`) would wait until that child exits.
fn launch(cmd: &mut Command) {
    match cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        // Reap the child so long-lived parents (the tray daemon) leave no zombies.
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(err) => eprintln!("failed to launch {}: {err}", cmd.get_program().to_string_lossy()),
    }
}

/// Launch another mode of this app (`shotcraft <args>`) without waiting for it.
pub fn spawn<I, S>(args: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    launch(this_app().args(args));
}

/// Run another mode of this app and wait until it has ended. Returns the id its process had.
pub fn run<I, S>(args: I) -> Option<u32>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut app = this_app();
    match app.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(mut child) => {
            let _ = child.wait();
            Some(child.id())
        }
        Err(err) => {
            eprintln!("failed to run {}: {err}", app.get_program().to_string_lossy());
            None
        }
    }
}

/// How `screen-access` ends when macOS says no. Errors end with 1, so they are not mistaken for it.
pub const NO_SCREEN_ACCESS: i32 = 3;

/// Whether a mode launched now may record the screen, or `None` when it could not find out. macOS keeps telling a
/// running process "no" after the user has allowed it, so this asks through a new one.
pub fn screen_access() -> Option<bool> {
    let status = this_app().arg("screen-access").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(NO_SCREEN_ACCESS) => Some(false),
        _ => None,
    }
}

/// A launched mode whose failure we report. Its stderr goes to a file in the run folder, not a pipe: a
/// child that outlives us would hold a caller's pipe open, and writing into one we closed would fail its `eprintln!`.
struct Watched {
    child: Child,
    log: PathBuf,
}

impl Watched {
    fn start(cmd: &mut Command, stdout: Stdio, dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let log = dir.join(format!("launch-{}-{}.log", std::process::id(), nanos()));
        let child = cmd.stdin(Stdio::null()).stdout(stdout).stderr(std::fs::File::create(&log)?).spawn()?;
        Ok(Self { child, log })
    }

    /// `what` failed, with the mode's error text (its stderr, else its exit status) once it has exited.
    fn failure(mut self, what: &str) -> Error {
        let status = self.child.wait().map(|s| s.to_string()).unwrap_or_default();
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let _ = std::fs::remove_file(&self.log);
        let text = text.trim();
        Error::Other(format!("{what}: {}", if text.is_empty() { &status } else { text }))
    }

    /// The mode started fine: let it run and reap it. Unix lets us unlink its log now; Windows only once it exits.
    fn detach(mut self) {
        let _ = std::fs::remove_file(&self.log);
        drop(std::thread::spawn(move || {
            let _ = self.child.wait();
            let _ = std::fs::remove_file(&self.log);
        }));
    }
}

/// How long a window mode gets to fail before it counts as open; failures such as no display or a bad file come within
/// milliseconds.
const OPEN_LIMIT: Duration = Duration::from_secs(2);

/// Launch a window mode like `spawn`, but report a launch that fails within the first two seconds, with the
/// mode's error text.
pub fn open<I, S>(args: I) -> Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    open_with(this_app().args(args), &run_dir(), OPEN_LIMIT, "the window did not open")
}

/// `open` for any command that opens something and may last as long as that does. `failed` says what went wrong.
pub(crate) fn open_with(cmd: &mut Command, dir: &Path, limit: Duration, failed: &str) -> Result<()> {
    let mut mode = Watched::start(cmd, Stdio::null(), dir)?;
    let end = Instant::now() + limit;
    while end.checked_duration_since(Instant::now()).is_some() {
        if let Some(status) = mode.child.try_wait()? {
            if !status.success() {
                return Err(mode.failure(failed));
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    mode.detach();
    Ok(())
}

pub fn notify(title: &str, body: &str) {
    launch(this_app().args(["notify", "--title", title]).env(NOTIFY_BODY_ENV, body));
}

/// A notification for something that went wrong: warning icon instead of a check mark.
pub fn warn(title: &str, body: &str) {
    launch(this_app().args(["notify", "--warning", "--title", title]).env(NOTIFY_BODY_ENV, body));
}

pub(crate) fn nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default()
}

/// Write `bytes` to a new file in the run folder for the clipboard helper. A failed write leaves no file behind.
fn temp_file(ext: &str, bytes: &[u8]) -> Result<PathBuf> {
    let dir = run_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("clip-{}-{}.{ext}", std::process::id(), nanos()));
    if let Err(e) = std::fs::write(&path, bytes) {
        let _ = std::fs::remove_file(&path);
        return Err(e.into());
    }
    Ok(path)
}

/// On X11/Wayland the clipboard lives only as long as the owning process, so a detached
/// helper (`clipboard-serve`) holds it until another app takes over; we return once it owns it.
/// Elsewhere the OS keeps the data after we exit.
pub fn copy_image(img: &RgbaImage) -> Result<()> {
    if cfg!(target_os = "linux") {
        // Not `img.save`: it ignores errors from its last write, so a full disk would leave a cut-off file.
        return serve_from("--image", &temp_file("png", &encode(img, ExportFormat::Png, 0)?)?);
    }
    arboard::Clipboard::new()?.set_image(image_data(img))?;
    Ok(())
}

pub fn copy_text(text: &str) -> Result<()> {
    if cfg!(target_os = "linux") {
        return serve_from("--text", &temp_file("txt", text.as_bytes())?);
    }
    arboard::Clipboard::new()?.set_text(text)?;
    Ok(())
}

fn image_data(img: &RgbaImage) -> arboard::ImageData<'_> {
    arboard::ImageData { width: img.width() as usize, height: img.height() as usize, bytes: Cow::Borrowed(img.as_raw()) }
}

/// The line `clipboard-serve` prints once it owns the clipboard.
const CLIPBOARD_READY: &str = "clipboard-ready";

/// How long a copy waits for the one before it, which normally takes a fraction of a second.
const TURN_LIMIT: Duration = Duration::from_secs(15);

/// How long `clipboard-serve` gets to answer. Only a display server that hangs should need this; it leaves room for
/// reading a large image from a slow network home.
const SERVE_LIMIT: Duration = Duration::from_secs(60);

/// Start `clipboard-serve` on `path` and wait until it owns the clipboard, or return its error.
fn serve_from(kind: &str, path: &Path) -> Result<()> {
    let deadline = Instant::now() + TURN_LIMIT;
    // One copy at a time until this returns, so that a helper cannot mistake a copy made at the same moment for its own.
    // Some network homes have no locks; a copy there is still worth making.
    let turn = std::fs::File::create(run_dir().join("clipboard.lock"));
    while turn.as_ref().is_ok_and(|file| matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))) {
        std::thread::sleep(Duration::from_millis(10));
        if Instant::now() >= deadline {
            let _ = std::fs::remove_file(path);
            return Err(Error::Other("the clipboard was not set: another copy has not finished".into()));
        }
    }
    let mut helper = Watched::start(this_app().args(["clipboard-serve", kind]).arg(path), Stdio::piped(), &run_dir())?;
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(out) = helper.child.stdout.take() {
        // A thread that cannot start takes `tx` with it, so the copy fails below instead of panicking here.
        let _ = std::thread::Builder::new().spawn(move || {
            let mut line = String::new();
            // The ready line, or nothing when the helper exits first.
            let _ = std::io::BufReader::new(out).read_line(&mut line);
            let _ = tx.send(line);
        });
    }
    let answer = rx.recv_timeout(SERVE_LIMIT);
    if answer.as_deref().is_ok_and(|line| line.trim_end() == CLIPBOARD_READY) {
        helper.detach();
        return Ok(());
    }
    let _ = std::fs::remove_file(path);
    let reason = if answer.is_err() {
        let _ = helper.child.kill();
        "the display server does not answer"
    } else if helper.child.wait()?.success() {
        // The helper reports its own errors. A clean exit means another app took the clipboard before the copy was confirmed.
        "another app took it first"
    } else {
        return Err(helper.failure("the clipboard was not set"));
    };
    let _ = helper.child.wait();
    let _ = std::fs::remove_file(&helper.log);
    Err(Error::Other(format!("the clipboard was not set: {reason}")))
}

/// Body of the `clipboard-serve` helper: take the clipboard, tell `serve_from`, then own it until someone else does.
pub fn serve_clipboard(image: Option<&Path>, text: Option<&Path>) -> Result<()> {
    #[cfg(target_os = "linux")]
    if let Some((path, mime)) = image.map(|path| (path, "image/png")).or(text.map(|path| (path, "text/plain;charset=utf-8")))
        && wayland_clipboard()
    {
        return hold_wayland(path, mime);
    }
    if let Some(path) = image {
        let img = image::open(path)?.into_rgba8();
        let _ = std::fs::remove_file(path);
        return hold(Clip::Image(img));
    }
    if let Some(path) = text {
        let s = std::fs::read_to_string(path)?;
        let _ = std::fs::remove_file(path);
        return hold(Clip::Text(s));
    }
    Err(Error::Other("nothing to serve".into()))
}

enum Clip {
    Image(RgbaImage),
    Text(String),
}

impl Clip {
    fn write(&self, set: arboard::Set<'_>) -> std::result::Result<(), arboard::Error> {
        match self {
            Clip::Image(img) => set.image(image_data(img)),
            Clip::Text(s) => set.text(s.as_str()),
        }
    }
}

/// How long the X server gets to show this helper as the clipboard owner (500 polls 10 ms apart); encoding a large image comes first.
#[cfg(target_os = "linux")]
const OWNER_POLLS: u32 = 500;

/// Write the clipboard once, waiting in a thread until another app takes it, and print the ready line once
/// this helper owns it. It never writes again, so an app taking the clipboard after the ready line is a newer copy.
#[cfg(target_os = "linux")]
fn hold(clip: Clip) -> Result<()> {
    use arboard::SetExtLinux;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
    use x11rb::protocol::xproto::ConnectionExt as _;
    let x11 = |e: &dyn std::fmt::Display| Error::Other(format!("clipboard: {e}"));
    // Ownership is proven by the PID the X server reports for a client, which names this process only over a local
    // Unix socket. Through a network display (`ssh -X` forwards to localhost:10) the server sees the forwarding
    // process, so other clients share that PID; refuse there rather than report a copy that may not be ours.
    let display = x11rb::reexports::x11rb_protocol::parse_display::parse_display(None).map_err(|e| x11(&e))?;
    if !display.host.is_empty() || display.protocol.as_deref().is_some_and(|protocol| protocol != "unix") {
        return Err(Error::Other("copying needs a local X display; over ssh -X or TCP the X server cannot tell this copy's owner from other clients".into()));
    }
    let (conn, _) = x11rb::connect(None).map_err(|e| x11(&e))?;
    let selection = conn.intern_atom(false, b"CLIPBOARD").map_err(|e| x11(&e))?.reply().map_err(|e| x11(&e))?.atom;
    let owner = || conn.get_selection_owner(selection).ok().and_then(|cookie| cookie.reply().ok()).map(|reply| reply.owner);
    // The PID the X server reports (X-Resource) for the client that created `xid`.
    let pid_of = |xid: u32| {
        let spec = ClientIdSpec { client: xid, mask: ClientIdMask::LOCAL_CLIENT_PID };
        conn.res_query_client_ids(&[spec]).ok()?.reply().ok()?.ids.first()?.value.first().copied()
    };
    // arboard's window comes from another connection of this process, so the server reports the same PID for it
    // as for ours, even inside a PID namespace. The core protocol cannot tell who owns a window, so without a PID
    // there is no proof of ownership: refuse before writing.
    let this_process = pid_of(conn.setup().resource_id_base)
        .ok_or_else(|| Error::Other("the X server does not report client PIDs (X-Resource), so the clipboard owner cannot be confirmed".into()))?;
    let writer = std::thread::spawn(move || -> Result<()> {
        let mut cb = arboard::Clipboard::new()?;
        clip.write(cb.set().wait())?;
        Ok(())
    });
    announce(writer, || owner().filter(|&window| window != x11rb::NONE).and_then(pid_of) == Some(this_process))
}

/// Print the ready line once `owned` sees this helper's copy on the clipboard, then wait for `writer`, which ends when
/// another app takes the clipboard.
#[cfg(target_os = "linux")]
fn announce(writer: std::thread::JoinHandle<Result<()>>, owned: impl Fn() -> bool) -> Result<()> {
    let mut ready = false;
    for _ in 0..OWNER_POLLS {
        ready = owned();
        if ready || writer.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if ready {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{CLIPBOARD_READY}").and_then(|()| out.flush());
    } else if !writer.is_finished() {
        return Err(Error::Other("this helper never became the clipboard owner".into()));
    }
    writer.join().map_err(|_| Error::Other("the clipboard thread panicked".into()))?
}

/// Whether arboard uses the Wayland clipboard here. Copies have to go to the clipboard `clipboard_image` reads, because
/// a compositor may not pass one on to the other.
#[cfg(target_os = "linux")]
fn wayland_clipboard() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some() && wl_clipboard_rs::utils::is_primary_selection_supported().is_ok()
}

/// Whether `data` is what `mime` promises: a PNG that reaches its last chunk, or UTF-8 text.
#[cfg(target_os = "linux")]
fn is_valid(data: &[u8], mime: &str) -> bool {
    if mime == "image/png" { data.starts_with(b"\x89PNG\r\n\x1a\n") && data.ends_with(b"IEND\xaeB`\x82") } else { std::str::from_utf8(data).is_ok() }
}

/// `hold` for the Wayland clipboard, which takes the file's bytes as they are.
#[cfg(target_os = "linux")]
fn hold_wayland(path: &Path, mime: &str) -> Result<()> {
    use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
    use wl_clipboard_rs::paste;
    let data = std::fs::read(path)?.into_boxed_slice();
    if !is_valid(&data, mime) {
        return Err(Error::Other(format!("{} is not valid {mime}", path.display())));
    }
    let _ = std::fs::remove_file(path);
    let types = || paste::get_mime_types(paste::ClipboardType::Regular, paste::Seat::Unspecified).unwrap_or_default();
    // The same bytes again under a type the clipboard does not list yet: once it does, the compositor has taken ours.
    // An app that picks it pastes the right thing too. The number tells this copy from older ones that a clipboard
    // manager may bring back, and stays small because XWayland keeps every name it sees.
    let mut mark = format!("{mime};shotcraft={}", std::process::id() % 1000);
    if types().contains(&mark) {
        mark.push('b');
    }
    let offer = |data, mime: &str| MimeSource { source: Source::Bytes(data), mime_type: MimeType::Specific(mime.into()) };
    let sources = vec![offer(data.clone(), mime), offer(data, &mark)];
    let mut options = Options::new();
    options.foreground(true);
    let writer = std::thread::spawn(move || options.copy_multi(sources).map_err(|e| Error::Other(format!("clipboard: {e}"))));
    announce(writer, || types().contains(&mark))
}

/// Elsewhere the OS keeps the clipboard after we exit, so one write is all.
#[cfg(not(target_os = "linux"))]
fn hold(clip: Clip) -> Result<()> {
    clip.write(arboard::Clipboard::new()?.set())?;
    Ok(())
}

pub fn clipboard_image() -> Result<RgbaImage> {
    let data = arboard::Clipboard::new()?.get_image().map_err(|_| Error::Other("the clipboard has no image".into()))?;
    RgbaImage::from_raw(data.width as u32, data.height as u32, data.bytes.into_owned()).ok_or_else(|| Error::Other("bad clipboard image".into()))
}

/// macOS-style default name: "Screenshot 2026-10-15 at 18.25.31.png".
pub fn default_file_name(format: ExportFormat) -> String {
    format!("Screenshot {}.{}", chrono::Local::now().format("%Y-%m-%d at %H.%M.%S"), format.ext())
}

/// Create `path`, or "name (2).ext", "name (3).ext"… when taken. Creation is exclusive, so two
/// processes saving in the same second never write to the same file.
fn create_unique(path: PathBuf) -> Result<(PathBuf, std::fs::File)> {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Screenshot").to_owned();
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("png").to_owned();
    let mut candidate = path.clone();
    for n in 2..10_000 {
        match std::fs::File::options().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => candidate = path.with_file_name(format!("{stem} ({n}).{ext}")),
            Err(e) => return Err(Error::Other(format!("cannot write {}: {e}", candidate.display()))),
        }
    }
    Err(Error::Other(format!("no free file name next to {}", path.display())))
}

/// Encode for saving or uploading. JPEG has no alpha, so transparency is flattened on white.
pub fn encode(img: &RgbaImage, format: ExportFormat, jpeg_quality: u8) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    match format {
        ExportFormat::Png => img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)?,
        ExportFormat::Webp => img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::WebP)?,
        ExportFormat::Jpeg => {
            let rgb = image::RgbImage::from_fn(img.width(), img.height(), |x, y| {
                let [r, g, b, a] = img.get_pixel(x, y).0;
                let mix = |c: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
                image::Rgb([mix(r), mix(g), mix(b)])
            });
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, jpeg_quality.clamp(1, 100));
            rgb.write_with_encoder(enc)?;
        }
    }
    Ok(out)
}

pub fn write_image(img: &RgbaImage, path: &Path, format: ExportFormat, settings: &Settings) -> Result<()> {
    let bytes = encode(img, format, settings.jpeg_quality)?;
    std::fs::write(path, bytes).map_err(|e| Error::Other(format!("cannot write {}: {e}", path.display())))
}

/// Save into the configured folder with the default name.
pub fn save_default(img: &RgbaImage, settings: &Settings) -> Result<PathBuf> {
    std::fs::create_dir_all(&settings.save_dir)?;
    let bytes = encode(img, settings.export_format, settings.jpeg_quality)?;
    let (path, mut file) = create_unique(settings.save_dir.join(default_file_name(settings.export_format)))?;
    if let Err(e) = file.write_all(&bytes) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(Error::Other(format!("cannot write {}: {e}", path.display())));
    }
    Ok(path)
}

/// HTTPS only, except to this machine (a local server or proxy): the request carries the screenshot and any credentials.
/// Returns whether it stays on this machine.
fn check_upload_url(url: &str) -> Result<bool> {
    let uri: ureq::http::Uri = url.parse().map_err(|e| Error::Other(format!("invalid upload URL: {e}")))?;
    let local = matches!(uri.host(), Some("localhost" | "127.0.0.1" | "[::1]" | "::1"));
    match uri.scheme_str() {
        Some("https") => Ok(local),
        Some("http") if local => Ok(true),
        _ => Err(Error::Other("the upload URL must start with https:// (http:// only for localhost)".into())),
    }
}

/// POST the image as `multipart/form-data` and extract the share link from the response.
pub fn upload(img: &RgbaImage, settings: &Settings) -> Result<String> {
    let cfg = &settings.upload;
    let url = cfg.url.trim();
    if url.is_empty() {
        return Err(Error::Other("set an upload endpoint in Settings → Upload first".into()));
    }
    let local = check_upload_url(url)?;
    let png = encode(img, ExportFormat::Png, 100)?;
    let boundary = format!("----shotcraft{:x}", nanos());
    let name = default_file_name(ExportFormat::Png);
    let mut body = Vec::with_capacity(png.len() + 512);
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{name}\"\r\nContent-Type: image/png\r\n\r\n", cfg.file_field)
            .as_bytes(),
    );
    body.extend_from_slice(&png);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let mut config = ureq::post(url)
        .config()
        // A redirect would carry the configured headers (API keys) to whatever host the server names.
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(120)));
    if local {
        // The proxy for the web can be another machine, which would get all of it.
        config = config.proxy(None);
    }
    let mut req = config.build().header("Content-Type", &format!("multipart/form-data; boundary={boundary}"));
    for h in &cfg.headers {
        if let Some((k, v)) = h.split_once(':') {
            req = req.header(k.trim(), v.trim());
        }
    }
    let mut resp = req.send(&body[..])?;
    if resp.status().is_redirection() {
        return Err(Error::Other(format!("the upload endpoint redirected (HTTP {}); enter the final URL in Settings → Upload", resp.status().as_u16())));
    }
    let text = resp.body_mut().read_to_string()?;
    extract_link(&text, &cfg.response_path)
}

/// The link in an upload response: the trimmed body, or the value at a dotted JSON path.
pub fn extract_link(body: &str, path: &str) -> Result<String> {
    let link = if path.trim().is_empty() {
        body.trim().to_owned()
    } else {
        let json: serde_json::Value = serde_json::from_str(body).map_err(|_| Error::Other("upload response is not JSON".into()))?;
        let mut v = &json;
        for key in path.trim().split('.') {
            v = match v {
                serde_json::Value::Array(a) => key.parse::<usize>().ok().and_then(|i| a.get(i)),
                _ => v.get(key),
            }
            .ok_or_else(|| Error::Other(format!("no `{path}` in upload response")))?;
        }
        v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string())
    };
    if !(link.starts_with("http://") || link.starts_with("https://")) {
        return Err(Error::Other(format!("upload response has no link: {link:.120}")));
    }
    Ok(link)
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Read};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn a_replaced_binary_is_launched_from_its_path() {
        let replaced = PathBuf::from("/opt/shot craft/shotcraft (deleted)");
        let expected = if cfg!(target_os = "linux") { PathBuf::from("/opt/shot craft/shotcraft") } else { replaced.clone() };
        assert_eq!(installed_path(replaced), expected);
        let current = PathBuf::from("/opt/shot craft/shotcraft");
        assert_eq!(installed_path(current.clone()), current);
    }

    #[test]
    fn an_appimage_starts_its_file_not_the_unpacked_folder() {
        let start = |exe: &str, appdir: Option<&str>, appimage: Option<&str>| {
            let (program, unpack) = start_command(exe.into(), appdir.map(PathBuf::from), appimage.map(PathBuf::from));
            (program.to_string_lossy().into_owned(), unpack)
        };
        let image = Some("/home/me/ShotCraft.AppImage");
        assert_eq!(start("/tmp/.mount_Sho/usr/bin/shotcraft", Some("/tmp/.mount_Sho"), image), ("/home/me/ShotCraft.AppImage".into(), false));
        let unpacked = "/tmp/appimage_extracted_0a1b";
        assert_eq!(start(&format!("{unpacked}/usr/bin/shotcraft"), Some(unpacked), image), ("/home/me/ShotCraft.AppImage".into(), true));
        assert_eq!(start("/usr/bin/shotcraft", None, None), ("/usr/bin/shotcraft".into(), false));
        assert_eq!(start("/usr/bin/shotcraft", Some("/tmp/.mount_Ter"), Some("/home/me/Terminal.AppImage")), ("/usr/bin/shotcraft".into(), false));
    }

    #[test]
    fn run_waits_until_the_mode_has_ended() {
        // This runs itself again. The name of the file to write goes along as a second test to look for.
        const FILE: &str = "shotcraft-run-";
        if let Some(file) = std::env::args().find(|arg| arg.contains(FILE)) {
            std::thread::sleep(Duration::from_millis(100));
            return std::fs::write(file, std::process::id().to_string()).unwrap();
        }
        let file = std::env::temp_dir().join(format!("{FILE}{}", std::process::id()));
        let process = run([std::ffi::OsStr::new("--exact"), "share::tests::run_waits_until_the_mode_has_ended".as_ref(), file.as_os_str()]);
        let written = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(file).unwrap();
        assert_eq!(process.unwrap().to_string(), written);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn wayland_copies_only_offer_what_the_type_promises() {
        let img = RgbaImage::new(2, 2);
        let png = encode(&img, ExportFormat::Png, 0).unwrap();
        assert!(is_valid(&png, "image/png"));
        assert!(!is_valid(&png[..png.len() - 1], "image/png"), "a cut-off PNG");
        assert!(!is_valid(&png[1..], "image/png"), "a PNG without its start");
        assert!(!is_valid(&encode(&img, ExportFormat::Jpeg, 95).unwrap(), "image/png"), "a JPEG");
        assert!(is_valid("grüße".as_bytes(), "text/plain;charset=utf-8"));
        assert!(!is_valid(b"\xff\xfe", "text/plain;charset=utf-8"), "text that is not UTF-8");
    }

    #[test]
    fn extracts_link_from_plain_and_json_bodies() {
        assert_eq!(extract_link("https://0x0.st/abc.png\n", "").unwrap(), "https://0x0.st/abc.png");
        let json = r#"{"data":{"files":[{"url":"https://x.test/1"}]}}"#;
        assert_eq!(extract_link(json, "data.files.0.url").unwrap(), "https://x.test/1");
        assert!(extract_link(json, "data.missing").is_err());
        assert!(extract_link("<html>error</html>", "").is_err());
    }

    #[test]
    fn save_names_never_collide() {
        let dir = std::env::temp_dir().join(format!("shotcraft-unique-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, _) = create_unique(dir.join("a.png")).unwrap();
        let (b, _) = create_unique(dir.join("a.png")).unwrap();
        assert_eq!((a, b), (dir.join("a.png"), dir.join("a (2).png")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn upload_needs_https_except_to_this_machine() {
        assert!(!check_upload_url("https://x.test/up").unwrap());
        assert!(check_upload_url("https://localhost/up").unwrap());
        assert!(check_upload_url("http://localhost:8080/up").unwrap());
        assert!(check_upload_url("http://127.0.0.1/up").unwrap());
        assert!(check_upload_url("http://[::1]:8080/up").unwrap());
        assert!(check_upload_url("http://x.test/up").is_err());
        assert!(check_upload_url("ftp://x.test/up").is_err());
    }

    /// Takes one request and answers it.
    fn answer(server: TcpListener, response: String) {
        let mut reader = BufReader::new(server.accept().unwrap().0);
        let mut len = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = v.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
        }
        reader.read_exact(&mut vec![0; len]).unwrap();
        reader.get_mut().write_all(response.as_bytes()).unwrap();
    }

    #[test]
    fn an_upload_to_this_machine_leaves_out_the_proxy() {
        // The proxy comes from the environment, so this runs itself again with one, at an address where nobody answers.
        const CHILD: &str = "SHOTCRAFT_TEST_UPLOAD";
        if let Ok(url) = std::env::var(CHILD) {
            let mut settings = Settings::default();
            settings.upload.url = url;
            return assert_eq!(upload(&RgbaImage::new(2, 2), &settings).unwrap(), "https://x.test/1");
        }
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/upload", server.local_addr().unwrap());
        let nobody = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        std::thread::spawn(|| answer(server, "HTTP/1.1 200 OK\r\nContent-Length: 16\r\nConnection: close\r\n\r\nhttps://x.test/1".into()));
        let mut again = Command::new(std::env::current_exe().unwrap());
        again.args(["--exact", "share::tests::an_upload_to_this_machine_leaves_out_the_proxy"]).env(CHILD, url);
        let out = again.env("ALL_PROXY", format!("http://{nobody}")).env_remove("NO_PROXY").env_remove("no_proxy").output().unwrap();
        let report = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && report.contains("1 passed"), "{report}");
    }

    #[test]
    fn upload_does_not_follow_redirects() {
        let elsewhere = TcpListener::bind("127.0.0.1:0").unwrap();
        elsewhere.set_nonblocking(true).unwrap();
        let target = format!("http://127.0.0.1:{}/", elsewhere.local_addr().unwrap().port());
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/upload", server.local_addr().unwrap().port());
        let response = format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let handle = std::thread::spawn(move || answer(server, response));
        let mut settings = Settings::default();
        settings.upload.url = url;
        settings.upload.headers = vec!["X-Api-Key: secret".into()];
        let err = upload(&RgbaImage::new(2, 2), &settings).unwrap_err();
        handle.join().unwrap();
        assert!(err.to_string().contains("redirected"), "{err}");
        assert!(elsewhere.accept().is_err(), "the redirect target was contacted");
    }

    #[test]
    fn jpeg_flattens_alpha_on_white() {
        let img = RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 0]));
        let bytes = encode(&img, ExportFormat::Jpeg, 95).unwrap();
        let back = image::load_from_memory(&bytes).unwrap().into_rgb8();
        assert!(back.get_pixel(4, 4).0.iter().all(|&c| c > 245));
    }
}
