//! Terminal sessions: one PTY per terminal pane (a tab starts with one),
//! streamed to xterm.js.
//!
//! Output path: a reader thread pulls bytes off the PTY into a buffer; a
//! flusher thread sends whatever has accumulated as one raw (non-JSON) channel
//! message at most every few ms, so heavy output becomes a few large writes
//! instead of thousands of small ones.
//!
//! Flow control: xterm.js acks bytes once it has parsed them. When too much is
//! unacked the flusher pauses, the buffer fills, and the reader stops reading,
//! so the PTY's own backpressure throttles the program (`cat huge.log` slows
//! down instead of freezing the UI).

use std::{
    collections::HashMap,
    io::{Read, Write},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tauri::{AppHandle, Manager, ipc::Channel, ipc::InvokeResponseBody};

/// Stop sending once this many bytes are in flight to xterm.js.
const MAX_UNACKED: usize = 512 * 1024;
/// Stop reading the PTY once this much output is buffered.
const MAX_BUFFERED: usize = 4 * 1024 * 1024;
/// Minimum gap between sends, so bursts coalesce.
const FLUSH_INTERVAL: Duration = Duration::from_millis(4);

#[derive(Default)]
struct Pipe {
    data: Vec<u8>,
    unacked: usize,
    closed: bool,
    /// The pane was closed (`stop`): what's left is for nobody.
    stopped: bool,
    channel: Option<Channel<InvokeResponseBody>>,
}

struct Output {
    pipe: Mutex<Pipe>,
    changed: Condvar,
}

impl Output {
    fn lock(&self) -> std::sync::MutexGuard<'_, Pipe> {
        self.pipe.lock().unwrap()
    }
}

struct Session {
    master: Box<dyn MasterPty + Send>,
    /// Input, written in order by the session's own thread: a program not
    /// reading its input blocks that thread, never the caller (`pty_write`
    /// runs on the main thread, so a blocked write froze the whole app).
    input: std::sync::mpsc::Sender<Vec<u8>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    output: Arc<Output>,
    pid: Option<u32>,
}

/// A pane's shell: `(tab, pane)`.
type Key = (u32, u32);

#[derive(Default)]
pub struct Terminals(Mutex<HashMap<Key, Session>>);

/// Input typed into a terminal as soon as its shell starts (`(tab, text)`),
/// for terminals opened to run a command.
static STARTUP_INPUT: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());

pub fn queue_startup_input(id: u32, text: String) {
    STARTUP_INPUT.lock().unwrap().push((id, text));
}

/// Folders new panes start in (the folder of the pane they split from).
static START_DIRS: Mutex<Vec<(Key, PathBuf)>> = Mutex::new(Vec::new());

/// Start a pane's shell in the folder another pane's shell is in.
pub fn start_beside(app: &AppHandle, key: Key, beside: Key) {
    let pid = app
        .state::<Terminals>()
        .0
        .lock()
        .unwrap()
        .get(&beside)
        .and_then(|s| s.pid);
    if let Some(dir) = pid.and_then(shell_dir) {
        START_DIRS.lock().unwrap().push((key, dir));
    }
}

/// A shell's working directory.
#[cfg(target_os = "macos")]
fn shell_dir(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: proc_pidinfo fills at most `size` bytes of the zeroed struct.
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as libc::c_int;
    let read = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    let path = info.pvi_cdir.vip_path.as_flattened();
    // SAFETY: c_char and u8 have the same size and layout.
    let path: &[u8] = unsafe { std::slice::from_raw_parts(path.as_ptr().cast(), path.len()) };
    let path = std::ffi::CStr::from_bytes_until_nul(path).ok()?;
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes()));
    path.is_dir().then_some(path)
}

#[cfg(not(target_os = "macos"))]
fn shell_dir(_pid: u32) -> Option<PathBuf> {
    None
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows: rows.max(1),
        cols: cols.max(1),
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn spawn(app: &AppHandle, key: Key, cols: u16, rows: u16) -> Result<Session, String> {
    let (id, _) = key;
    let pair = native_pty_system()
        .openpty(size(cols, rows))
        .map_err(|e| e.to_string())?;

    // The user's login shell, like Terminal.app.
    let mut cmd = CommandBuilder::new_default_prog();
    let dir = {
        let mut dirs = START_DIRS.lock().unwrap();
        dirs.iter()
            .position(|(k, _)| *k == key)
            .map(|i| dirs.remove(i).1)
    };
    if let Some(dir) = dir.or_else(|| std::env::var_os("HOME").map(PathBuf::from)) {
        cmd.cwd(dir);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM_PROGRAM", "Ternt");
    if std::env::var_os("LANG").is_none() {
        cmd.env("LANG", "en_US.UTF-8");
    }

    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    // Drop our copy of the slave so the reader sees EOF when the shell exits.
    drop(pair.slave);
    let killer = child.clone_killer();
    let pid = child.process_id();
    std::thread::spawn(move || {
        let _ = child.wait();
    });

    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let (input, typed) = std::sync::mpsc::channel::<Vec<u8>>();
    // Ends when the session goes (its sender with it) or the shell does.
    std::thread::spawn(move || {
        for bytes in typed {
            if writer.write_all(&bytes).is_err() {
                break;
            }
        }
    });
    // The tty buffers this until the shell reads it, so no need to wait.
    let startup = {
        let mut queue = STARTUP_INPUT.lock().unwrap();
        queue
            .iter()
            .position(|(tab, _)| *tab == id)
            .map(|i| queue.remove(i).1)
    };
    if let Some(text) = startup {
        let _ = input.send(text.into_bytes());
    }
    let output = Arc::new(Output {
        pipe: Mutex::new(Pipe::default()),
        changed: Condvar::new(),
    });

    let out = output.clone();
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            // EOF or EIO both mean the shell is gone.
            let n = match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let mut pipe = out.lock();
            while pipe.data.len() > MAX_BUFFERED && !pipe.closed {
                pipe = out.changed.wait(pipe).unwrap();
            }
            if pipe.stopped {
                break;
            }
            pipe.data.extend_from_slice(&buf[..n]);
            out.changed.notify_all();
        }
        out.lock().closed = true;
        out.changed.notify_all();
    });

    let out = output.clone();
    let app = app.clone();
    std::thread::spawn(move || {
        loop {
            let (chunk, channel) = {
                let mut pipe = out.lock();
                loop {
                    let ready = !pipe.data.is_empty()
                        && pipe.unacked < MAX_UNACKED
                        && pipe.channel.is_some();
                    if ready || pipe.stopped || (pipe.closed && pipe.data.is_empty()) {
                        break;
                    }
                    pipe = out.changed.wait(pipe).unwrap();
                }
                if pipe.stopped || pipe.data.is_empty() {
                    break; // the pane was closed, or closed and drained
                }
                let chunk = std::mem::take(&mut pipe.data);
                pipe.unacked += chunk.len();
                out.changed.notify_all();
                (chunk, pipe.channel.clone().unwrap())
            };
            let _ = channel.send(InvokeResponseBody::Raw(chunk));
            std::thread::sleep(FLUSH_INTERVAL);
        }
        on_exit(&app, key);
    });

    Ok(Session {
        master: pair.master,
        input,
        killer,
        output,
        pid,
    })
}

/// The shell exited on its own: close its pane (the tab, if it was the
/// last one), like a terminal app would.
fn on_exit(app: &AppHandle, key: Key) {
    if app
        .state::<Terminals>()
        .0
        .lock()
        .unwrap()
        .remove(&key)
        .is_some()
    {
        let _ = crate::browser::close_pane(app, key.0, key.1);
    }
}

fn stop(mut session: Session) {
    let _ = session.killer.kill();
    let mut pipe = session.output.lock();
    pipe.closed = true;
    pipe.stopped = true;
    pipe.data = Vec::new();
    pipe.channel = None;
    session.output.changed.notify_all();
}

/// Kill every shell of a tab (it's being closed).
pub fn kill(app: &AppHandle, id: u32) {
    let terminals = app.state::<Terminals>();
    let mut sessions = terminals.0.lock().unwrap();
    let keys: Vec<Key> = sessions.keys().filter(|k| k.0 == id).copied().collect();
    for key in keys {
        stop(sessions.remove(&key).expect("listed above"));
    }
}

/// Kill one pane's shell (the pane is being closed).
pub fn kill_pane(app: &AppHandle, id: u32, pane: u32) {
    let session = app
        .state::<Terminals>()
        .0
        .lock()
        .unwrap()
        .remove(&(id, pane));
    if let Some(session) = session {
        stop(session);
    }
}

/// Start the shell for a terminal pane, or reattach to it if it's running
/// (e.g. after the terminal webview reloads).
#[tauri::command]
pub async fn pty_spawn(
    app: AppHandle,
    id: u32,
    pane: u32,
    cols: u16,
    rows: u16,
    channel: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    if !crate::browser::has_pane(&app, id, pane) {
        return Err(format!("tab {id} has no terminal pane {pane}"));
    }
    let terminals = app.state::<Terminals>();
    let mut sessions = terminals.0.lock().unwrap();
    let session = match sessions.entry((id, pane)) {
        std::collections::hash_map::Entry::Occupied(entry) => {
            let session = entry.into_mut();
            let _ = session.master.resize(size(cols, rows));
            session
        }
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(spawn(&app, (id, pane), cols, rows)?)
        }
    };
    let mut pipe = session.output.lock();
    pipe.channel = Some(channel);
    pipe.unacked = 0;
    session.output.changed.notify_all();
    Ok(())
}

#[tauri::command]
pub fn pty_write(app: AppHandle, id: u32, pane: u32, data: String) -> Result<(), String> {
    let terminals = app.state::<Terminals>();
    let sessions = terminals.0.lock().unwrap();
    sessions
        .get(&(id, pane))
        .ok_or("no such terminal")?
        .input
        .send(data.into_bytes())
        .map_err(|_| "the shell has exited".to_string())
}

#[tauri::command]
pub fn pty_resize(app: AppHandle, id: u32, pane: u32, cols: u16, rows: u16) -> Result<(), String> {
    let terminals = app.state::<Terminals>();
    let sessions = terminals.0.lock().unwrap();
    let session = sessions.get(&(id, pane)).ok_or("no such terminal")?;
    session
        .master
        .resize(size(cols, rows))
        .map_err(|e| e.to_string())
}

/// xterm.js has parsed `bytes` more bytes.
#[tauri::command]
pub fn pty_ack(app: AppHandle, id: u32, pane: u32, bytes: usize) {
    let terminals = app.state::<Terminals>();
    let sessions = terminals.0.lock().unwrap();
    if let Some(session) = sessions.get(&(id, pane)) {
        let mut pipe = session.output.lock();
        pipe.unacked = pipe.unacked.saturating_sub(bytes);
        session.output.changed.notify_all();
    }
}

/// A program in a terminal copied `text` (OSC 52: tmux, vim, Claude Code…,
/// often over ssh).
#[tauri::command]
pub fn pty_copy(app: AppHandle, text: String) {
    crate::native::copy_to_clipboard(&app, text);
}
