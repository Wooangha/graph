//! A real terminal: a shell on a pseudo console (ConPTY on Windows) whose output feeds an
//! `alacritty_terminal` screen. The UI reads the screen grid and writes keystrokes back.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

pub use alacritty_terminal::term::TermMode;

type Writer = Arc<Mutex<Box<dyn Write + Send>>>;

/// Receives what the emulator wants to tell the outside: replies to queries, title changes.
#[derive(Clone)]
pub struct Listener {
    writer: Writer,
    title: Arc<Mutex<Option<String>>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => {
                if let Ok(mut w) = self.writer.lock() {
                    let _ = w.write_all(text.as_bytes());
                    let _ = w.flush();
                }
            }
            Event::Title(t) => *self.title.lock().unwrap() = Some(t),
            Event::ResetTitle => *self.title.lock().unwrap() = None,
            _ => {}
        }
    }
}

pub struct PtyTerminal {
    term: Arc<FairMutex<Term<Listener>>>,
    writer: Writer,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    version: Arc<AtomicU64>,
    exited: Arc<AtomicBool>,
    title: Arc<Mutex<Option<String>>>,
    size: Mutex<(u16, u16)>,
    cwd: PathBuf,
}

/// The shell to start: PowerShell 7 when installed, else Windows PowerShell; `$SHELL` elsewhere.
fn shell() -> CommandBuilder {
    #[cfg(windows)]
    {
        let pwsh = which("pwsh.exe");
        let mut cmd = CommandBuilder::new(pwsh.unwrap_or_else(|| "powershell.exe".into()));
        cmd.arg("-NoLogo");
        cmd
    }
    #[cfg(not(windows))]
    {
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut cmd = CommandBuilder::new(std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()));
        // As Terminal does: PATH is set up in the login files there (`~/.zprofile`).
        #[cfg(target_os = "macos")]
        cmd.arg("-l");
        cmd
    }
}

#[cfg(windows)]
fn which(exe: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(exe)).find(|p| p.is_file()).map(|p| p.display().to_string())
}

impl PtyTerminal {
    pub fn spawn(cwd: &Path, cols: u16, rows: u16) -> anyhow::Result<Self> {
        Self::spawn_command(shell(), cwd, cols, rows)
    }

    /// Runs one program instead of a shell. A `.cmd` or `.bat` (npm's shims) needs `cmd.exe`.
    pub fn spawn_program(program: &Path, args: &[String], cwd: &Path, cols: u16, rows: u16) -> anyhow::Result<Self> {
        let batch = cfg!(windows)
            && program.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
        let mut cmd = if batch {
            let mut cmd = CommandBuilder::new("cmd.exe");
            cmd.args(["/d", "/c"]);
            cmd.arg(program);
            cmd
        } else {
            CommandBuilder::new(program)
        };
        cmd.args(args);
        Self::spawn_command(cmd, cwd, cols, rows)
    }

    /// Opens an interactive SSH session in a pseudo terminal, running `remote_cmd` there if given
    /// (one-time key registration, or a `cd` into the workspace).
    pub fn spawn_ssh_with_options(
        target: &str,
        ssh_port: Option<u16>,
        identity_file: Option<&str>,
        proxy_jump: Option<&str>,
        remote_cmd: Option<&str>,
        cols: u16,
        rows: u16,
    ) -> anyhow::Result<Self> {
        let mut cmd = CommandBuilder::new("ssh");
        cmd.arg("-t");
        // A dropped network ends the session within ~45 s instead of leaving a frozen shell.
        for opt in
            ["ServerAliveInterval=15", "ServerAliveCountMax=3", "ConnectTimeout=10", "StrictHostKeyChecking=accept-new"]
        {
            cmd.arg("-o");
            cmd.arg(opt);
        }
        if let Some(jump) = proxy_jump.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("-J");
            cmd.arg(jump);
        }
        if let Some(port) = ssh_port {
            cmd.arg("-p");
            cmd.arg(port.to_string());
        }
        if let Some(identity) = identity_file.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("-o");
            cmd.arg("IdentitiesOnly=yes");
            cmd.arg("-i");
            cmd.arg(identity);
        }
        cmd.arg("--");
        cmd.arg(target);
        if let Some(command) = remote_cmd {
            cmd.arg(command);
        }
        Self::spawn_command(cmd, &std::env::current_dir()?, cols, rows)
    }

    fn spawn_command(mut cmd: CommandBuilder, cwd: &Path, cols: u16, rows: u16) -> anyhow::Result<Self> {
        let (cols, rows) = (cols.max(2), rows.max(1));
        let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })?;
        if cwd.is_dir() {
            cmd.cwd(cwd);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        // An app opened from Finder has no locale, and programs would then garble anything but ASCII.
        #[cfg(target_os = "macos")]
        if ["LC_ALL", "LC_CTYPE", "LANG"].iter().all(|v| std::env::var_os(v).is_none_or(|v| v.is_empty())) {
            cmd.env("LANG", "en_US.UTF-8");
        }
        let mut child = pair.slave.spawn_command(cmd)?;
        let killer = child.clone_killer();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader()?;
        let writer: Writer = Arc::new(Mutex::new(pair.master.take_writer()?));
        let title = Arc::new(Mutex::new(None));
        let listener = Listener { writer: writer.clone(), title: title.clone() };
        let config = Config { scrolling_history: 5_000, ..Config::default() };
        let term = Arc::new(FairMutex::new(Term::new(config, &TermSize::new(cols as usize, rows as usize), listener)));
        let version = Arc::new(AtomicU64::new(1));
        let exited = Arc::new(AtomicBool::new(false));
        {
            let (term, version, exited) = (term.clone(), version.clone(), exited.clone());
            std::thread::Builder::new().name("pty-reader".into()).spawn(move || {
                let mut parser: Processor = Processor::new();
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut t = term.lock();
                            parser.advance(&mut *t, &buf[..n]);
                            drop(t);
                            version.fetch_add(1, Ordering::Release);
                        }
                    }
                }
                exited.store(true, Ordering::Release);
                version.fetch_add(1, Ordering::Release);
            })?;
        }
        {
            // ConPTY keeps the reader open after the shell ends, so watch the process itself.
            let (version, exited) = (version.clone(), exited.clone());
            std::thread::Builder::new().name("pty-wait".into()).spawn(move || {
                let _ = child.wait();
                exited.store(true, Ordering::Release);
                version.fetch_add(1, Ordering::Release);
            })?;
        }
        Ok(Self {
            term,
            writer,
            master: Mutex::new(pair.master),
            killer: Mutex::new(killer),
            version,
            exited,
            title,
            size: Mutex::new((cols, rows)),
            cwd: cwd.to_path_buf(),
        })
    }

    /// Bumps whenever the screen may have changed.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn title(&self) -> Option<String> {
        self.title.lock().unwrap().clone()
    }

    pub fn write(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        // Typing jumps back to the live screen.
        {
            let mut t = self.term.lock();
            t.selection = None;
            if t.grid().display_offset() != 0 {
                t.scroll_display(Scroll::Bottom);
                self.version.fetch_add(1, Ordering::Release);
            }
        }
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(bytes);
            let _ = w.flush();
        }
    }

    /// Sends pasted text, wrapped in bracketed-paste markers when the program asked for them.
    pub fn paste(&self, text: &str) {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.mode().contains(TermMode::BRACKETED_PASTE) {
            self.write(format!("\x1b[200~{text}\x1b[201~").as_bytes());
        } else {
            self.write(text.as_bytes());
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let (cols, rows) = (cols.max(2), rows.max(1));
        let mut size = self.size.lock().unwrap();
        if *size == (cols, rows) {
            return;
        }
        *size = (cols, rows);
        let _ = self.master.lock().unwrap().resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
        self.term.lock().resize(TermSize::new(cols as usize, rows as usize));
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn size(&self) -> (u16, u16) {
        *self.size.lock().unwrap()
    }

    /// Scrolls the view into history (positive = up).
    pub fn scroll(&self, lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(lines));
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    /// Clears the screen and scrollback, as `cls` + history wipe would.
    pub fn clear(&self) {
        {
            let mut t = self.term.lock();
            t.scroll_display(Scroll::Bottom);
            t.grid_mut().clear_history();
        }
        // Let the shell redraw its prompt on a clean screen.
        self.write(b"\x0c");
        self.version.fetch_add(1, Ordering::Release);
    }

    /// Starts a selection at a grid point (`line` counts from the top of the live screen).
    pub fn select_start(&self, ty: SelectionType, point: Point, side: Side) {
        self.term.lock().selection = Some(Selection::new(ty, point, side));
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn select_update(&self, point: Point, side: Side) {
        if let Some(sel) = self.term.lock().selection.as_mut() {
            sel.update(point, side);
        }
        self.version.fetch_add(1, Ordering::Release);
    }

    /// Drops a selection that covers nothing (a plain click).
    pub fn select_finish(&self) {
        let mut t = self.term.lock();
        if t.selection.as_ref().is_some_and(|s| s.is_empty()) {
            t.selection = None;
            self.version.fetch_add(1, Ordering::Release);
        }
    }

    pub fn has_selection(&self) -> bool {
        self.term.lock().selection.as_ref().is_some_and(|s| !s.is_empty())
    }

    pub fn selection_text(&self) -> Option<String> {
        self.term.lock().selection_to_string().filter(|s| !s.is_empty())
    }

    pub fn clear_selection(&self) {
        let mut t = self.term.lock();
        if t.selection.take().is_some() {
            self.version.fetch_add(1, Ordering::Release);
        }
    }

    pub fn display_offset(&self) -> usize {
        self.term.lock().grid().display_offset()
    }

    /// Runs `f` with the locked emulator (for drawing).
    pub fn with_term<R>(&self, f: impl FnOnce(&Term<Listener>) -> R) -> R {
        f(&self.term.lock())
    }

    /// Every line of history and screen as plain text.
    pub fn text(&self) -> String {
        self.with_term(|t| {
            let grid = t.grid();
            let top = -(grid.history_size() as i32);
            let bottom = grid.screen_lines() as i32;
            let mut out = Vec::new();
            for line in top..bottom {
                let row = &grid[alacritty_terminal::index::Line(line)];
                let mut s = String::new();
                for col in 0..grid.columns() {
                    let cell = &row[alacritty_terminal::index::Column(col)];
                    if !cell.flags.contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER) {
                        s.push(cell.c);
                    }
                }
                out.push(s.trim_end().to_string());
            }
            while out.last().is_some_and(|l| l.is_empty()) {
                out.pop();
            }
            out.join("\n")
        })
    }
}

impl Drop for PtyTerminal {
    fn drop(&mut self) {
        let _ = self.killer.lock().unwrap().kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_program_runs_with_its_arguments_and_then_ends() {
        // On Windows a `.cmd` in a folder with a space and an apostrophe, as npm's can be.
        let cli = crate::runtime::cli_jobs::fake::FakeCli::new(Some("1.0"));
        let args = ["auth".to_string(), "login".to_string()];
        let t = PtyTerminal::spawn_program(&cli.exe(), &args, &cli.dir, 100, 30).expect("spawn");
        let start = Instant::now();
        while !(t.exited() && t.text().contains("ran auth login")) {
            assert!(start.elapsed() < Duration::from_secs(20), "screen was:\n{}", t.text());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn shell_runs_commands_and_keeps_state() {
        let dir = std::env::temp_dir();
        let t = PtyTerminal::spawn(&dir, 100, 30).expect("spawn shell");
        let wait_for = |needle: &str| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(20) {
                if t.text().contains(needle) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            false
        };
        // A variable set by one command is visible to the next: one live session.
        // Neither command holds the expected text itself, which the shell echoes.
        let commands: [&[u8]; 2] = if cfg!(windows) {
            [b"$x = 'pty' + 'ok'\r", b"Write-Output \"[$x]\"\r"]
        } else {
            [b"x=pty''ok\r", b"echo \"[$x]\"\r"]
        };
        commands.iter().for_each(|c| t.write(c));
        assert!(wait_for("[ptyok]"), "screen was:\n{}", t.text());
        // Select the output word by cells and read it back.
        // Shell startup/profile diagnostics can leave text before the command output.
        // Search cells directly: byte offsets and text rows differ from grid coordinates
        // when diagnostics contain Unicode or have already scrolled into history.
        use alacritty_terminal::index::{Column, Line};
        let output_start = t
            .with_term(|term| {
                let grid = term.grid();
                for row in -(grid.history_size() as i32)..grid.screen_lines() as i32 {
                    for col in 0..grid.columns().saturating_sub(6) {
                        if "[ptyok]"
                            .chars()
                            .enumerate()
                            .all(|(offset, ch)| grid[Line(row)][Column(col + offset)].c == ch)
                        {
                            return Some(Point::new(Line(row), Column(col)));
                        }
                    }
                }
                None
            })
            .unwrap_or_else(|| panic!("output line missing; screen was:\n{}", t.text()));
        let output_end = Point::new(output_start.line, Column(output_start.column.0 + 6));
        t.select_start(SelectionType::Simple, output_start, Side::Left);
        t.select_update(output_end, Side::Right);
        assert_eq!(t.selection_text().as_deref(), Some("[ptyok]"));
        t.clear_selection();
        assert!(!t.has_selection());
        t.resize(60, 20);
        assert_eq!(t.size(), (60, 20));
        t.write(b"exit\r");
        let start = Instant::now();
        while !t.exited() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(t.exited());
    }
}
