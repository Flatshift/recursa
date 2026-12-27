//! What `recursa run` says on stderr while it measures: a live chart on a screen of its own where someone is
//! watching a terminal with room for it, one line redrawn in place in a smaller one, and a plain line per finished phase
//! everywhere else.

use crate::board::{self, ACCENT, BOLD, DIM, GREEN, Paint};
use recursa_engine::bench::{self, Mode, RunConfig, RunHandle, RunState, TestKind};
use std::cmp::Ordering;
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often to redraw the line.
pub const TICK: Duration = Duration::from_millis(100);
/// How often a phase still running says so where the line can't be redrawn.
const PLAIN_EVERY: Duration = Duration::from_secs(30);
pub const WIDTH: usize = 79;
/// The shortest terminal the live chart fits, with a few resolvers in it.
const ROWS: usize = 20;

/// A phase's id, its name, what it is doing and what to say when it ends without a result to show.
const PHASES: [(&str, &str, &str, &str); 10] = [
    ("setup", "Setup", "checking your network and reaching each resolver", "checked your network"),
    ("warmup", "Warm-up", "filling each resolver's cache", "filled each resolver's cache"),
    ("extended", "Extended", "asking every resolver the same names", "asked every resolver the same names"),
    ("cached", "Cached", "timing names each resolver already holds", "no resolver to rank"),
    ("uncached", "Uncached", "timing names no resolver can have cached", "no resolver to rank"),
    ("tld", "TLD", "timing names that need the TLD servers", "no resolver to rank"),
    ("path", "Path check", "measuring the distance to each resolver", "measured the distance to each resolver"),
    ("probes", "Probes", "checking what each resolver supports", "checked what each resolver supports"),
    ("cdn", "CDN mapping", "timing the CDN edges each resolver picks", "timed the CDN edges each resolver picks"),
    ("intel", "Network intel", "looking up each resolver's network", "looked up each resolver's network"),
];

fn phase(id: &str) -> Option<&'static (&'static str, &'static str, &'static str, &'static str)> {
    PHASES.iter().find(|p| p.0 == id)
}

/// Whether the terminal behind `stream` acts on escape codes.
#[cfg(not(windows))]
pub fn escapes<S>(_stream: &S) -> bool {
    anstyle_query::term_supports_color()
}

/// Switch on escape codes in the console behind `stream`, and whether that worked. Only this stream is touched, since
/// the other may be going to a file.
#[cfg(windows)]
pub fn escapes(stream: &impl std::os::windows::io::AsRawHandle) -> bool {
    use windows_sys::Win32::System::Console::{ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, SetConsoleMode};
    let (console, mut mode) = (stream.as_raw_handle(), 0);
    // SAFETY: the handle is this process's own open stream, and both calls refuse one that isn't a console.
    unsafe { GetConsoleMode(console, &mut mode) != 0 && SetConsoleMode(console, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0 }
}

/// The columns and rows of the terminal behind `stream`.
#[cfg(not(windows))]
pub fn size(stream: &impl std::os::fd::AsRawFd) -> Option<(usize, usize)> {
    // SAFETY: a winsize is four integers, and the call fills it in or fails.
    let mut w: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(stream.as_raw_fd(), libc::TIOCGWINSZ, &mut w) } == 0;
    (ok && w.ws_col > 0).then_some((w.ws_col.into(), w.ws_row.into()))
}

/// The columns and rows of the console window behind `stream`.
#[cfg(windows)]
pub fn size(stream: &impl std::os::windows::io::AsRawHandle) -> Option<(usize, usize)> {
    use windows_sys::Win32::System::Console::{CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo};
    // SAFETY: the struct is plain integers, and the call fills it in or refuses a handle that isn't a console.
    let mut b: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetConsoleScreenBufferInfo(stream.as_raw_handle(), &mut b) } != 0;
    let side = |from: i16, to: i16| usize::try_from(i32::from(to) - i32::from(from) + 1).unwrap_or(0);
    ok.then(|| (side(b.srWindow.Left, b.srWindow.Right), side(b.srWindow.Top, b.srWindow.Bottom)))
}

/// Whether the terminal is this run's to draw on, not that of a shell which has it in the background.
#[cfg(unix)]
pub fn foreground() -> bool {
    // SAFETY: both calls only read a process group. The first fails where stderr isn't the controlling terminal.
    let owner = unsafe { libc::tcgetpgrp(libc::STDERR_FILENO) };
    owner < 0 || owner == unsafe { libc::getpgrp() }
}

/// Windows has no such notion. `start /b` runs a program with Ctrl-C turned off, though, and that says the same: the
/// shell reads the keys. The flag is in the process's own parameters, and no documented call returns it.
#[cfg(windows)]
pub fn foreground() -> bool {
    use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, PROCESS_BASIC_INFORMATION};
    const CTRL_C_OFF: usize = 1;
    let mut info = PROCESS_BASIC_INFORMATION::default();
    // SAFETY: the call fills in the struct it is given the size of, or fails. The block and the parameters it points to
    // are this process's own and last as long as it does. `Reserved2` starts with the console's handle and its flags.
    unsafe {
        let read = NtQueryInformationProcess(
            GetCurrentProcess(),
            ProcessBasicInformation,
            (&raw mut info).cast(),
            size_of::<PROCESS_BASIC_INFORMATION>() as u32,
            std::ptr::null_mut(),
        );
        if read != 0 || info.PebBaseAddress.is_null() {
            return true;
        }
        let parameters = (*info.PebBaseAddress).ProcessParameters;
        parameters.is_null() || (*parameters).Reserved2[1] as usize & CTRL_C_OFF == 0
    }
}

/// Whether the terminal writes typed keys on the screen: set it, and return whether that changed anything.
#[cfg(unix)]
fn echo(on: bool) -> bool {
    // SAFETY: a termios is plain integers, and the calls fill it in or fail.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if !foreground() || libc::tcgetattr(libc::STDERR_FILENO, &mut t) != 0 || (t.c_lflag & libc::ECHO != 0) == on {
            return false;
        }
        t.c_lflag ^= libc::ECHO;
        libc::tcsetattr(libc::STDERR_FILENO, libc::TCSANOW, &t) == 0
    }
}

/// A Windows console writes typed keys only while a program reads them.
#[cfg(not(unix))]
fn echo(_on: bool) -> bool {
    false
}

/// Drop the keys typed so far, which the shell would otherwise read as a command.
pub fn drop_keys() {
    #[cfg(unix)]
    if foreground() {
        // SAFETY: the call touches no memory.
        unsafe { libc::tcflush(libc::STDERR_FILENO, libc::TCIFLUSH) };
    }
    #[cfg(windows)]
    if foreground() {
        // SAFETY: neither call touches memory, and the second refuses a handle that isn't a console.
        unsafe {
            use windows_sys::Win32::System::Console::{FlushConsoleInputBuffer, GetStdHandle, STD_INPUT_HANDLE};
            FlushConsoleInputBuffer(GetStdHandle(STD_INPUT_HANDLE));
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Nothing,
    /// One line, with the cursor at its start.
    Line,
    /// The chart, on its own screen.
    Chart,
}

/// What this run has on the terminal.
struct Screen {
    shown: Shown,
    /// Whether the chart turned off the writing of typed keys, which many terminals also send for the mouse wheel.
    muted: bool,
}

/// Held by whoever writes to the terminal, so that a signal or a crash can take down what is there.
static SCREEN: Mutex<Screen> = Mutex::new(Screen { shown: Shown::Nothing, muted: false });
/// Set while the process is about to end or stop: nothing more is drawn.
static AWAY: AtomicBool = AtomicBool::new(false);

fn screen() -> MutexGuard<'static, Screen> {
    SCREEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The codes that make way for `to`. Both ends of the chart's screen clear what they leave, for a terminal that has only
/// the one screen.
fn codes(from: Shown, to: Shown) -> &'static str {
    match (from, to) {
        (Shown::Chart, Shown::Chart) => "",
        (_, Shown::Chart) => "\r\x1b[J\x1b[?1049h",
        (Shown::Chart, _) => "\x1b[H\x1b[J\x1b[?1049l",
        (Shown::Line, Shown::Nothing) => "\r\x1b[J",
        _ => "",
    }
}

impl Screen {
    /// Write `text`, which shows `to`.
    fn write(&mut self, to: Shown, text: &str) {
        let from = std::mem::replace(&mut self.shown, to);
        if to == Shown::Chart && from != to {
            self.muted = echo(false);
        }
        let mut e = std::io::stderr().lock();
        let _ = e.write_all((codes(from, to).to_owned() + text).as_bytes()).and_then(|()| e.flush());
        if from == Shown::Chart && to != from {
            drop_keys();
            if std::mem::take(&mut self.muted) {
                echo(true);
            }
        }
    }

    fn leave(&mut self) {
        if self.shown != Shown::Nothing {
            self.write(Shown::Nothing, "");
        }
    }
}

/// How long to wait for a terminal that takes no text before going on without it.
const PATIENCE: Duration = Duration::from_millis(300);

/// Give the terminal back before the process ends or stops. The thread that draws may hold the screen, stuck on a
/// terminal paused with Ctrl-S, so this waits on a thread of its own and then lets the terminal go on.
fn give_back() {
    AWAY.store(true, SeqCst);
    let (done, wait) = mpsc::channel();
    std::thread::spawn(move || {
        let mut screen = screen();
        if AWAY.load(SeqCst) {
            screen.leave();
        }
        let _ = done.send(());
    });
    if wait.recv_timeout(PATIENCE).is_err() {
        #[cfg(unix)]
        if foreground() {
            // SAFETY: neither call touches memory. Linux undoes a Ctrl-S only after a stop of the program's own.
            unsafe {
                libc::tcflow(libc::STDERR_FILENO, libc::TCOOFF);
                libc::tcflow(libc::STDERR_FILENO, libc::TCOON);
            }
        }
        let _ = wait.recv_timeout(PATIENCE);
    }
}

/// From here on, whatever ends or stops the process gives the terminal back first, and a crash reports itself there. The
/// signals have tasks of their own, since the caller's may be waiting to write. `quit` ends the process with a code.
pub fn watch(quit: impl Fn(i32) + Clone + Send + 'static) {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // The thread that crashed may be the one holding the screen, so this doesn't wait for it for ever.
        let give_up = Instant::now() + PATIENCE;
        let mut held = loop {
            match SCREEN.try_lock() {
                Ok(screen) => break Some(screen),
                Err(TryLockError::Poisoned(e)) => break Some(e.into_inner()),
                Err(TryLockError::WouldBlock) if Instant::now() > give_up => break None,
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        if let Some(screen) = &mut held {
            screen.leave();
        }
        report(info);
    }));

    #[cfg(unix)]
    for (number, code) in [(libc::SIGTERM, Some(143)), (libc::SIGQUIT, Some(131)), (libc::SIGTSTP, None)] {
        use tokio::signal::unix::{SignalKind, signal};
        if ignored(number) {
            continue;
        }
        let Ok(mut caught) = signal(SignalKind::from_raw(number)) else { continue };
        let quit = quit.clone();
        tokio::spawn(async move {
            while caught.recv().await.is_some() {
                give_back();
                match code {
                    Some(code) => quit(code),
                    None => stop_here(),
                }
                AWAY.store(false, SeqCst);
            }
        });
    }
    #[cfg(windows)]
    if let Ok(mut caught) = tokio::signal::windows::ctrl_break() {
        tokio::spawn(async move {
            caught.recv().await;
            give_back();
            quit(130);
        });
    }
}

/// Whether whoever started this process told it to ignore the signal, as a script does for what it runs in the background.
#[cfg(unix)]
fn ignored(signal: i32) -> bool {
    // SAFETY: a sigaction is plain data, and the call fills it in or fails.
    unsafe {
        let mut now: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut now) == 0 && now.sa_sigaction == libc::SIG_IGN
    }
}

/// Do what Ctrl-Z does to a program that doesn't catch it: stop until told to go on, unless there is no shell to say so.
#[cfg(unix)]
fn stop_here() {
    // SAFETY: a sigaction is plain data, zero is a valid one with no flags, and the handler taken out is put back.
    unsafe {
        let (mut default, mut ours): (libc::sigaction, libc::sigaction) = (std::mem::zeroed(), std::mem::zeroed());
        default.sa_sigaction = libc::SIG_DFL;
        if libc::sigaction(libc::SIGTSTP, &default, &mut ours) == 0 {
            libc::raise(libc::SIGTSTP);
            libc::sigaction(libc::SIGTSTP, &ours, std::ptr::null_mut());
        }
    }
}

/// How long each phase of this run should take, in run order and ms. Mirrors `runEstimateMs` in the UI.
pub fn estimates(c: &RunConfig, resolvers: usize, targets: usize) -> Vec<(&'static str, f64)> {
    let (r, t, samples) = (resolvers as f64, targets as f64, c.samples as f64);
    let quick = c.mode == Mode::Quick;
    let each = 35.0 / t.clamp(1.0, 8.0);
    let mut v = vec![("setup", 4000.0), ("warmup", t * 11.0 * if quick { each } else { 4.0 })];
    if c.mode == Mode::Extended {
        v.push(("extended", samples * c.pace.gap_ms() as f64));
        return v;
    }
    for test in &c.tests {
        let (id, round) = match test {
            TestKind::Cached => ("cached", (t * 4.0).max(43.0)),
            TestKind::Uncached => ("uncached", (t * 4.0).max(70.0)),
            TestKind::Tld => ("tld", (t * 4.0).max((t / r.max(1.0)).ceil() * 100.0 + 60.0)),
        };
        v.push((id, samples * if quick { t * each } else { round }));
    }
    v.push(("path", 3000.0));
    if c.probes {
        v.push(("probes", (r / 8.0).ceil() * 2500.0 + 6000.0));
    }
    if c.cdn {
        v.push(("cdn", 5000.0 + r * 300.0));
    }
    v.push(("intel", 20000.0));
    v
}

/// The time left: what remains of this phase, at the pace it has kept once a tenth is done, and the estimates after it.
fn left(plan: &[(&str, f64)], id: &str, in_phase: f64, done: u32, total: u32) -> f64 {
    let Some(at) = plan.iter().position(|p| p.0 == id) else { return 0.0 };
    let this = if total > 0 && done * 10 >= total {
        in_phase * f64::from(total.saturating_sub(done)) / f64::from(done)
    } else {
        (plan[at].1 - in_phase).max(0.0)
    };
    this + plan[at + 1..].iter().map(|p| p.1).sum::<f64>()
}

/// A time as a clock shows it: 0:24, 1:05:00.
fn clock(ms: f64) -> String {
    let s = (ms / 1000.0).round() as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// A time in words: 24 s, 1 min 12 s, 1 h 5 min.
pub fn span(ms: f64) -> String {
    let s = (ms / 1000.0).round() as u64;
    match s {
        0..60 => format!("{s} s"),
        60..3600 if s % 60 == 0 => format!("{} min", s / 60),
        60..3600 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, s / 60 % 60),
    }
}

/// The run's mode, as its first line and its summary name it.
pub fn mode(c: &RunConfig) -> &'static str {
    match c.mode {
        Mode::Accurate => "Accurate test",
        Mode::Quick => "Quick test",
        Mode::Extended => "Extended test",
    }
}

/// "6 resolvers over UDP and DoT".
pub fn scope(s: &RunState) -> String {
    let mut how: Vec<String> = Vec::new();
    for t in &s.targets {
        let v = crate::via(t.transport, t.family);
        if !how.contains(&v) {
            how.push(v);
        }
    }
    let n = s.resolvers.len();
    format!("{n} resolver{} over {}", if n == 1 { "" } else { "s" }, crate::list(&how))
}

/// The line for the phase under way.
fn line(id: &str, done: u32, total: u32, elapsed: f64, left: f64) -> String {
    let Some(&(_, name, doing, _)) = phase(id) else { return String::new() };
    let time = match left {
        // One slow answer decides how long this takes, so its pace says nothing about the time left.
        _ if id == "intel" => format!("{} elapsed", clock(elapsed)),
        ..3000.0 => format!("{} elapsed, almost done", clock(elapsed)),
        _ => format!("{} elapsed, about {} left", clock(elapsed), clock(left)),
    };
    // Some phases only report when they end, so what they are doing stands in for a bar that wouldn't move.
    if done == 0 || total == 0 {
        let full = format!("  {name:<14}{doing}  {time}");
        return if full.chars().count() > WIDTH { format!("  {name:<14}{time}") } else { full };
    }
    let part = f64::from(done.min(total)) / f64::from(total);
    let full = (part * 12.0) as usize;
    let bar = format!("  {name:<14}{}{} {:>3.0}%", "█".repeat(full), "░".repeat(12 - full), (part * 100.0).floor());
    let counted = format!("{bar}  {done}/{total}  {time}");
    if counted.chars().count() > WIDTH { format!("{bar}  {time}") } else { counted }
}

/// What a finished phase found, or did.
fn outcome(s: &RunState, id: &str) -> String {
    let silent = s.targets.iter().filter(|t| t.state != "ready").count();
    if silent > 0 && matches!(id, "setup" | "warmup") {
        return format!("{silent} of {} didn't answer", s.targets.len());
    }
    if id == "warmup" && s.config.mode == Mode::Extended {
        return "opened a connection to each resolver".into();
    }
    let best = s
        .targets
        .iter()
        .filter(|t| t.state == "ready" && !t.intercepted && !bench::is_baseline(s, t))
        .filter_map(|t| Some((t.stats.get(id)?.p50, t)))
        .filter(|(ms, _)| ms.is_finite())
        .min_by(|a, b| a.0.total_cmp(&b.0));
    match best {
        Some((ms, t)) => format!("lowest median {ms:.1} ms, {}", crate::label(t)),
        None => phase(id).map_or("", |p| p.3).into(),
    }
}

/// The characters a line shows, without its escape codes: each runs from ESC to its `m`.
pub fn width(line: &str) -> usize {
    line.split('\x1b').enumerate().map(|(i, p)| if i == 0 { p } else { p.split_once('m').map_or("", |p| p.1) }.chars().count()).sum()
}

/// `line` with at most `most` characters showing. The escape codes after the cut stay, so its colours still end.
pub fn cut(line: String, most: usize) -> String {
    if width(&line) <= most {
        return line;
    }
    let (mut out, mut shown, mut code) = (String::new(), 0, false);
    for c in line.chars() {
        code |= c == '\x1b';
        if code {
            out.push(c);
            code = c != 'm';
            continue;
        }
        shown += 1;
        match shown.cmp(&most) {
            Ordering::Less => out.push(c),
            Ordering::Equal => out.push('…'),
            Ordering::Greater => {}
        }
    }
    out
}

/// What the verdict rests on, which the checks after the speed tests can still change.
type Basis = Vec<(usize, bool, bool, Option<u64>, u64)>;

fn basis(s: &RunState) -> Basis {
    let of = |r: &bench::Ranked| (r.target.idx, r.eligible(), r.target.intercepted, r.composite.map(f64::to_bits), r.success.to_bits());
    bench::ranked(s).iter().map(of).collect()
}

#[derive(PartialEq)]
enum Show {
    /// Redrawn in place.
    Live,
    /// A line at a time.
    Plain,
    Nothing,
}

pub struct Progress {
    show: Show,
    /// Whether the output is a terminal that can show the run live.
    watched: bool,
    /// What the next [`Progress::flush`] writes.
    out: String,
    /// Empty until the run knows its targets.
    plan: Vec<(&'static str, f64)>,
    /// How many of the run's `timings` have been read.
    read: usize,
    /// The phase under way and when it began, in ms since the run started.
    now: Option<(String, f64)>,
    said: Instant,
    stopping: bool,
    /// The terminal's columns and rows.
    size: (usize, usize),
    /// The lines on screen that the next [`Progress::draw`] replaces.
    drawn: Vec<String>,
    /// Whether the chart's own screen is up.
    full: bool,
    /// Where the chart ends, in ms. The one printed at the end keeps it.
    pub axis: f64,
    /// How much of the progress bar is full, which never goes back when an estimate changes.
    part: f64,
    /// The answer, once the speed tests are done.
    verdict: Option<String>,
    /// What the answer was last worked out from, and the thread still at it.
    judged: Basis,
    judging: Option<JoinHandle<String>>,
}

impl Progress {
    /// `quiet` is output meant for a program: it gets progress only where someone is watching.
    pub fn new(quiet: bool) -> Self {
        let stderr = std::io::stderr();
        let terminal = stderr.is_terminal();
        let watched = terminal && escapes(&stderr);
        let show = if watched {
            Show::Live
        } else if terminal || !quiet {
            Show::Plain
        } else {
            Show::Nothing
        };
        Progress {
            show,
            watched,
            out: String::new(),
            plan: vec![],
            read: 0,
            now: None,
            said: Instant::now(),
            stopping: false,
            size: (0, 0),
            drawn: vec![],
            full: false,
            axis: 0.0,
            part: 0.0,
            verdict: None,
            judged: vec![],
            judging: None,
        }
    }

    /// Replace the one line last drawn, or leave the chart's screen for it. It is cut to one row, short of the last
    /// column, which clearing the rest of the line would empty. The cursor stays at its start, where a `^C` does no harm.
    fn draw(&mut self, line: String) {
        self.put(vec![line], false);
    }

    /// Draw `lines` on one row each: from the top of the chart's own screen when `full`, else over the line last drawn.
    ///
    /// That screen has no history, so a terminal that changes size leaves no old rows behind, and what was there before
    /// the run comes back when it closes.
    fn put(&mut self, lines: Vec<String>, full: bool) {
        if self.show != Show::Live {
            return;
        }
        if full != self.full {
            self.full = full;
            self.drawn.clear();
        }
        let lines: Vec<_> = lines.into_iter().map(|l| if self.size.0 > 0 { cut(l, self.size.0 - 1) } else { l }).collect();
        if lines == self.drawn {
            return;
        }
        self.out += if full { "\x1b[H" } else { "\r" };
        self.out += &format!("\x1b[?7l{}\x1b[K\x1b[J\r\x1b[?7h", lines.join("\x1b[K\n"));
        self.drawn = lines;
    }

    /// Print a line that stays.
    fn say(&mut self, text: &str) {
        self.draw(String::new());
        if self.show != Show::Nothing {
            self.out += text;
            self.out.push('\n');
        }
    }

    fn flush(&mut self) {
        let mut screen = screen();
        if self.out.is_empty() || AWAY.load(SeqCst) {
            return;
        }
        let shown = if self.full {
            Shown::Chart
        } else if self.drawn.iter().any(|l| !l.is_empty()) {
            Shown::Line
        } else {
            Shown::Nothing
        };
        screen.write(shown, &std::mem::take(&mut self.out));
    }

    /// Draw in place only while the terminal is this run's. In the background someone may be typing there, or a script may
    /// be waiting for a run that `timeout` gave a process group of its own. The two look the same from here, so both get a
    /// line at a time, and a chart still up is taken down.
    fn settle(&mut self) {
        if !self.watched {
            return;
        }
        self.show = if foreground() { Show::Live } else { Show::Plain };
        if self.show == Show::Plain {
            self.full = false;
            self.drawn.clear();
            let mut screen = screen();
            if screen.shown == Shown::Chart {
                screen.leave();
            }
        }
    }

    /// Before the run, and until it knows its targets: nothing to count yet.
    pub fn checking(&mut self) {
        self.settle();
        self.draw("Checking your network".into());
        self.flush();
    }

    fn start(&mut self, s: &RunState) {
        let c = &s.config;
        self.plan = estimates(c, s.resolvers.len(), s.targets.len());
        if self.charts(s) {
            return;
        }
        let what = if c.mode == Mode::Extended {
            format!("{} lookups each", c.samples)
        } else {
            let names: Vec<&str> = c.tests.iter().filter_map(|t| phase(t.key())).map(|p| p.1).collect();
            format!("{}, {} queries each", names.join(", "), c.samples)
        };
        let total = self.plan.iter().map(|p| p.1).sum::<f64>();
        self.say(&format!("Testing {}: {what}.", scope(s)));
        // The terminal sends Ctrl-C to what is in the foreground.
        let hint = if foreground() { " Ctrl-C stops it and shows the results so far." } else { "" };
        self.say(&format!("This takes about {}.{hint}\n", span(total)));
    }

    /// Catch up with the run. The state is let go before the chart is worked out and before anything is written: neither
    /// a long run's samples nor a terminal that is slow to take the text may hold up the run.
    pub fn update(&mut self, h: &RunHandle) {
        self.settle();
        if screen().shown == Shown::Nothing {
            // Nothing is up yet, or a pause or a crash took it down.
            self.drawn.clear();
        }
        let size = size(&std::io::stderr()).unwrap_or_default();
        if self.size != size {
            // The terminal has moved or cut off some of what it showed.
            self.size = size;
            self.drawn.clear();
        }
        let s = h.state();
        if self.charts(&s) {
            let copy = s.clone();
            drop(s);
            self.read_state(&copy);
            self.judge(copy);
        } else {
            self.read_state(&s);
            drop(s);
        }
        self.flush();
    }

    /// Work out the verdict once the speed tests are done, and again when what it rests on has changed. It redraws the
    /// samples thousands of times, so it has a thread of its own, which nothing waits for.
    fn judge(&mut self, s: RunState) {
        if let Some(done) = self.judging.take_if(|j| j.is_finished()) {
            self.verdict = done.join().ok();
        }
        if self.judging.is_some() || !self.followed_up() {
            return;
        }
        let now = basis(&s);
        if self.judged != now {
            self.judged = now;
            self.judging = Some(std::thread::spawn(move || crate::verdict(&s)));
        }
    }

    /// Whether to draw the chart: the Extended test has no figures until it ends, and a small terminal has no room.
    fn charts(&self, s: &RunState) -> bool {
        self.show == Show::Live && s.config.mode != Mode::Extended && self.size.0 >= board::NARROW && self.size.1 >= ROWS
    }

    /// Whether the speed tests are over and what follows them is under way.
    fn followed_up(&self) -> bool {
        self.now.as_ref().is_some_and(|(id, _)| matches!(id.as_str(), "path" | "probes" | "cdn" | "intel"))
    }

    /// The whole live view: what is being run, how far it is, the chart, and the answer once there is one.
    fn board(&mut self, s: &RunState, id: &str, elapsed: f64, left: f64) -> Vec<String> {
        let paint = Paint(!anstyle_query::no_color());
        let &(_, name, doing, _) = phase(id).unwrap_or(&PHASES[0]);
        let title = format!(", {}, {} queries each", scope(s), s.config.samples);
        let mut top = paint.on(BOLD, mode(&s.config)) + &title;
        let hint = "   Ctrl-C ends it early";
        if mode(&s.config).len() + title.chars().count() + hint.len() <= WIDTH {
            top += &paint.on(DIM, hint);
        }

        let now = self.plan.iter().position(|p| p.0 == id).unwrap_or(0);
        let steps = self.plan.iter().enumerate().filter(|(_, p)| !matches!(p.0, "setup" | "warmup")).map(|(i, p)| {
            let step = phase(p.0).and_then(|p| p.1.split(' ').next()).unwrap_or("");
            match i.cmp(&now) {
                Ordering::Less => format!("{} {step}", paint.on(GREEN, "✓")),
                Ordering::Equal => paint.on(ACCENT, "▸ ") + &paint.on(BOLD, step),
                Ordering::Greater => paint.on(DIM, &format!("· {step}")),
            }
        });
        let steps = steps.collect::<Vec<_>>().join("   ");

        self.part = self.part.max(elapsed / (elapsed + left).max(1.0));
        let full = (self.part * 48.0) as usize;
        let time = match left {
            // One slow answer decides how long this takes, so its pace says nothing about the time left.
            _ if id == "intel" => String::new(),
            ..3000.0 => ", almost done".into(),
            _ => format!(", about {} left", clock(left)),
        };
        let bar = paint.on(ACCENT, &"━".repeat(full)) + &paint.on(DIM, &"─".repeat(48 - full));
        let mut lines = vec![top, String::new(), format!("  {steps}"), format!("  {bar}  {}{time}", clock(elapsed)), String::new()];

        let mut end = Vec::new();
        if let Some(v) = self.verdict.as_ref().filter(|_| self.followed_up()) {
            end.push(String::new());
            end.extend(crate::wrap(v).lines().map(|l| paint.on(BOLD, l)));
            end.push(paint.on(DIM, &format!("Speed tests are done. {}{}.", doing[..1].to_uppercase(), &doing[1..])));
        }
        let running = s.config.tests.iter().copied().find(|t| t.key() == id);
        // Besides the rows, the chart has a caption, a header and a key.
        let most = self.size.1.saturating_sub(lines.len() + end.len() + 3);
        lines.extend(board::chart(s, running, &mut self.axis, self.size.0, Some(most), &format!("{name}: {doing}"), paint));
        lines.extend(end);
        lines
    }

    /// A line for each phase that has ended, and the one under way.
    fn read_state(&mut self, s: &RunState) {
        if self.stopping || s.targets.is_empty() {
            return;
        }
        if self.plan.is_empty() {
            self.start(s);
        }
        for (id, at) in &s.timings[self.read..] {
            self.read += 1;
            let known = phase(id).is_some();
            if !known && id != "done" {
                continue;
            }
            if let Some((was, from)) = self.now.take() {
                let name = phase(&was).map_or("", |p| p.1);
                if !self.charts(s) {
                    self.say(&format!("  {name:<14}{:>10}  {}", span(*at as f64 - from), outcome(s, &was)));
                }
            }
            self.now = known.then(|| (id.clone(), *at as f64));
            self.said = Instant::now();
        }
        let Some((id, from)) = self.now.clone() else { return };
        let elapsed = (bench::now_ms() - s.started_at) as f64;
        let left = left(&self.plan, &id, elapsed - from, s.done, s.total);
        if self.charts(s) {
            let lines = self.board(s, &id, elapsed, left);
            return self.put(lines, true);
        }
        let text = line(&id, s.done, s.total, elapsed, left);
        if self.show == Show::Plain && self.said.elapsed() >= PLAIN_EVERY {
            self.said = Instant::now();
            self.say(&text);
        }
        self.draw(text);
    }

    /// Ctrl-C was pressed: say so whatever the output is for, since someone is there.
    pub fn stop(&mut self) {
        self.stopping = true;
        self.clear();
        eprintln!("\nStopping. Press Ctrl-C again to quit without the results.");
    }

    /// Clear what was drawn for whatever is printed next.
    pub fn clear(&mut self) {
        self.settle();
        self.draw(String::new());
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use recursa_engine::bench::TargetInfo;

    #[test]
    fn time_left_follows_the_phases_own_pace_once_a_tenth_is_done() {
        let plan = [("cached", 10_000.0), ("path", 3000.0)];
        assert_eq!(left(&plan, "cached", 4000.0, 5, 100), 9000.0);
        assert_eq!(left(&plan, "cached", 4000.0, 20, 100), 19_000.0);
        assert_eq!(left(&plan, "cached", 40_000.0, 0, 100), 3000.0);
        assert_eq!(left(&plan, "path", 1000.0, 15, 15), 0.0);
    }

    #[test]
    fn a_run_is_planned_from_what_it_was_asked_to_do() {
        let ids = |c: &RunConfig| estimates(c, 2, 2).iter().map(|p| p.0).collect::<Vec<_>>();
        let mut c = RunConfig::with_resolvers(vec![]);
        assert_eq!(ids(&c), ["setup", "warmup", "cached", "uncached", "tld", "path", "probes", "cdn", "intel"]);
        c.tests = vec![TestKind::Tld];
        (c.probes, c.cdn) = (false, false);
        assert_eq!(ids(&c), ["setup", "warmup", "tld", "path", "intel"]);
        c.mode = Mode::Extended;
        assert_eq!(ids(&c), ["setup", "warmup", "extended"]);
    }

    #[test]
    fn the_line_fits_eighty_columns() {
        for (id, ..) in PHASES {
            for (done, total) in [(0, 0), (0, 9), (1, 3), (39_999, 40_000)] {
                for ms in [0.0, 754_000.0, 7_540_000.0] {
                    let l = line(id, done, total, ms, ms);
                    assert!(l.chars().count() <= WIDTH, "{l}");
                }
            }
        }
        assert_eq!(
            line("cached", 133, 360, 24_000.0, 41_000.0),
            "  Cached        ████░░░░░░░░  36%  133/360  0:24 elapsed, about 0:41 left"
        );
        assert_eq!(line("intel", 2, 3, 17_000.0, 3000.0), "  Network intel ████████░░░░  66%  2/3  0:17 elapsed");
    }

    fn live(size: (usize, usize)) -> Progress {
        Progress { show: Show::Live, size, ..Progress::new(true) }
    }

    #[test]
    fn the_chart_has_a_screen_of_its_own() {
        let mut p = live((80, 24));
        p.draw("Checking".into());
        p.out.clear();
        p.put(vec!["one".into(), "two".into()], true);
        assert_eq!(p.out, "\x1b[H\x1b[?7lone\x1b[K\ntwo\x1b[K\x1b[J\r\x1b[?7h");
        p.out.clear();
        p.put(vec!["one".into()], true);
        assert_eq!(p.out, "\x1b[H\x1b[?7lone\x1b[K\x1b[J\r\x1b[?7h");
        p.out.clear();
        p.draw("line".into());
        assert_eq!(p.out, "\r\x1b[?7lline\x1b[K\x1b[J\r\x1b[?7h");
    }

    #[test]
    fn whatever_is_shown_makes_way_for_the_next() {
        use Shown::{Chart, Line, Nothing};
        assert_eq!(codes(Line, Chart), "\r\x1b[J\x1b[?1049h");
        assert_eq!([codes(Chart, Line), codes(Chart, Nothing)], ["\x1b[H\x1b[J\x1b[?1049l"; 2]);
        assert_eq!(codes(Line, Nothing), "\r\x1b[J");
        assert_eq!([codes(Chart, Chart), codes(Line, Line), codes(Nothing, Line)], [""; 3]);
    }

    #[test]
    fn a_long_line_takes_one_row() {
        let mut p = live((80, 24));
        p.put(vec![format!("\x1b[1m{}\x1b[0m", "x".repeat(102)), "two".into()], true);
        assert_eq!(p.drawn[0], format!("\x1b[1m{}…\x1b[0m", "x".repeat(78)));
    }

    #[test]
    fn the_verdict_is_worked_out_again_only_when_its_ground_changes() {
        let mut s = crate::board::tests::run(&[("Near", &[Some(10); 4]), ("Far", &[Some(40); 4])]);
        let mut p = Progress::new(true);
        let settle = |p: &mut Progress, s: &RunState| {
            p.judge(s.clone());
            while p.judging.is_some() {
                std::thread::sleep(Duration::from_millis(5));
                p.judge(s.clone());
            }
            p.verdict.clone()
        };
        p.now = Some(("tld".into(), 0.0));
        assert_eq!(settle(&mut p, &s), None);
        p.now = Some(("path".into(), 0.0));
        let first = settle(&mut p, &s);
        assert_eq!(first, Some(crate::verdict(&s)));
        p.now = Some(("cdn".into(), 0.0));
        p.judge(s.clone());
        assert!(p.judging.is_none());
        s.targets[0].intercepted = true;
        let second = settle(&mut p, &s);
        assert_ne!(second, first);
        assert_eq!(second, Some(crate::verdict(&s)));
    }

    #[test]
    fn the_live_view_fits_its_terminal() {
        let mut s = crate::board::tests::run(&[("Near", &[Some(10); 4]), ("Far", &[Some(40); 4])]);
        s.targets = s.targets.iter().cycle().take(30).cloned().enumerate().map(|(idx, t)| TargetInfo { idx, ..t }).collect();
        let mut p = live((80, 24));
        p.read = 3;
        p.plan = estimates(&s.config, 30, 30);
        for id in ["setup", "warmup", "uncached", "path", "intel"] {
            p.now = Some((id.into(), 0.0));
            p.verdict = Some("word ".repeat(30));
            let lines = p.board(&s, id, 9000.0, 30_000.0);
            assert!(lines.len() <= 24, "{id}: {lines:#?}");
        }
    }

    #[test]
    fn times_read_as_words() {
        assert_eq!([span(24_400.0), span(60_000.0), span(72_000.0), span(3_900_000.0)], ["24 s", "1 min", "1 min 12 s", "1 h 5 min"]);
    }
}
