//! The menu `recursa` opens in a terminal. It sets up the direct commands and runs each as its own process, so what it
//! does is always something that can be typed, and the results stay in the terminal's history.

use crate::board::{ACCENT, BOLD, DIM, Paint};
use crate::progress;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use recursa_engine::app::AppState;
use recursa_engine::bench::{self, Family, Mode, Pacing, RunConfig};
use recursa_engine::catalog::Resolver;
use serde_json::Value;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The transports, tests and checks as the commands take them, and as the menu names them.
const TRANSPORTS: [(&str, &str); 4] = [("udp", "UDP"), ("tcp", "TCP"), ("dot", "DoT"), ("doh", "DoH")];
const TESTS: [(&str, &str); 3] = [("cached", "Cached"), ("uncached", "Uncached"), ("tld", "TLD")];
const CHECKS: [(&str, &str, &str); 6] = [
    ("capabilities", "Capabilities", "DNSSEC, client subnet, encryption and other features each resolver supports."),
    ("malware", "Malware and phishing blocking", "Looks up the test names blocking services publish."),
    ("ads", "Ad and tracker blocking", "Looks up common ad and tracker hosts."),
    (
        "adult",
        "Adult-content blocking",
        "Looks up the adult-content test domains Cloudflare and Cisco OpenDNS publish. The network can see these lookups.",
    ),
    ("cdn", "CDN mapping quality", "How close the servers are that each resolver sends you to."),
    (
        "live",
        "Live threat test",
        "Looks up about 20 real malware hosts through each resolver and never connects to them. Security tools may flag the lookups or block this computer.",
    ),
];
const SAMPLES: [u32; 3] = [30, 60, 100];
const LOOKUPS: [u32; 2] = [5000, 10000];
const NTP_SAMPLES: [u32; 2] = [4, 8];
/// Where a setting's value starts on its line.
const LABEL: usize = 18;

/// Whether someone is there to use a menu, on a terminal that can show one.
pub fn fits() -> bool {
    let (out, err) = (std::io::stdout(), std::io::stderr());
    std::io::stdin().is_terminal() && err.is_terminal() && out.is_terminal() && progress::foreground() && progress::escapes(&out)
}

/// Show the menu until the user quits.
pub async fn open(db: Option<PathBuf>) {
    // While a command runs, Ctrl-C is for it. The menu itself reads Ctrl-C as a key.
    tokio::spawn(async { while tokio::signal::ctrl_c().await.is_ok() {} });
    #[cfg(unix)]
    for (kind, code) in [(libc::SIGTERM, 143), (libc::SIGHUP, 129)] {
        if let Ok(mut caught) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::from_raw(kind)) {
            tokio::spawn(async move {
                caught.recv().await;
                // Held until the end, so no command starts meanwhile and the menu doesn't go on after the one that ends.
                let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(pid) = *running {
                    end(pid);
                }
                leave();
                std::process::exit(code);
            });
        }
    }
    #[cfg(windows)]
    if let Ok(mut caught) = tokio::signal::windows::ctrl_break() {
        tokio::spawn(async move {
            caught.recv().await;
            leave();
            std::process::exit(130);
        });
    }
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        leave();
        report(info);
    }));
    let code = tokio::task::spawn_blocking(move || show(db)).await.unwrap_or(101);
    std::process::exit(code);
}

/// The process id of the command that is running, if one is.
static RUNNING: Mutex<Option<u32>> = Mutex::new(None);

/// End the running command, and give it a second to put the terminal back.
#[cfg(unix)]
fn end(pid: u32) {
    let pid = pid as libc::pid_t;
    // SAFETY: these only signal a process, and signal 0 only asks whether it is there.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
        for _ in 0..50 {
            if libc::kill(pid, 0) != 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// Whether the menu's own screen is up. It isn't while a command's output is waiting to be read.
static SHOWN: AtomicBool = AtomicBool::new(false);

/// Take the terminal: the menu has a screen of its own, and reads keys as they are pressed.
fn enter() -> std::io::Result<()> {
    enable_raw_mode()?;
    SHOWN.store(true, Ordering::SeqCst);
    print!("\x1b[?1049h\x1b[?25l");
    std::io::stdout().flush()
}

/// Give the terminal back, once.
fn leave() {
    if crossterm::terminal::is_raw_mode_enabled().unwrap_or(false) {
        let _ = disable_raw_mode();
    }
    // Leaving a screen that isn't up would put the cursor back where it was when the menu last opened.
    if SHOWN.swap(false, Ordering::SeqCst) {
        print!("\x1b[?25h\x1b[?1049l");
        let _ = std::io::stdout().flush();
    }
}

fn show(db: Option<PathBuf>) -> i32 {
    let mut menu = Menu::new(db);
    menu.load();
    let paint = Paint(!anstyle_query::no_color());
    if let Err(e) = enter() {
        leave();
        eprintln!("Couldn't read keys from this terminal: {e}. `recursa serve` opens the interface in your browser.");
        return 1;
    }
    loop {
        let size = progress::size(&std::io::stdout()).unwrap_or((80, 24));
        let lines = menu.view(paint).fit(size);
        print!("\x1b[H{}\x1b[K\x1b[J", rows(&lines, size.0));
        let _ = std::io::stdout().flush();
        let key = match event::read() {
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => k,
            Ok(_) => continue,
            Err(_) => {
                leave();
                return 1;
            }
        };
        let step = if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == KeyCode::Char('c') { Step::Quit } else { Step::Stay }
        } else {
            menu.key(key.code)
        };
        match step {
            Step::Stay => {}
            Step::Quit => {
                leave();
                return 0;
            }
            Step::Run(args) => {
                leave();
                if !run(&menu.line(&args), &menu.with_db(&args), paint) {
                    return 0;
                }
                if enter().is_err() {
                    leave();
                    return 1;
                }
                menu.load();
            }
        }
    }
}

/// The lines as they go to the terminal. One as wide as the window runs on into the next, so that copying the two gives
/// one line.
fn rows(lines: &[String], cols: usize) -> String {
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            // Clearing to the end of a full row would take its last character.
            out += match progress::width(&lines[i - 1]) < cols {
                true => "\x1b[K\r\n",
                false if line.is_empty() => "\r\n",
                false => "",
            };
        }
        out += line;
    }
    out
}

/// `text` in pieces as wide as the window.
fn fold(text: &str, cols: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars.chunks(cols.max(1)).map(|c| c.iter().collect()).collect()
}

/// Run one command where its output stays, and wait to go back. Returns whether to.
fn run(line: &str, args: &[String], paint: Paint) -> bool {
    println!("{}\n", paint.on(DIM, line));
    let started = {
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        let child = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).spawn());
        *running = child.as_ref().ok().map(|c| c.id());
        child
    };
    let ended = started.and_then(|mut child| child.wait());
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if let Err(e) = ended {
        eprintln!("Couldn't start it: {e}");
    }
    println!("\n{}", paint.on(DIM, "Press Enter for the menu, or q to quit."));
    if enable_raw_mode().is_err() {
        return false;
    }
    progress::drop_keys();
    let back = loop {
        match event::read() {
            Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => match k.code {
                KeyCode::Enter | KeyCode::Esc => break true,
                KeyCode::Char('q') => break false,
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break false,
                _ => {}
            },
            Ok(_) => {}
            Err(_) => break false,
        }
    };
    let _ = disable_raw_mode();
    back
}

/// What a key asks for.
#[derive(Debug, PartialEq)]
enum Step {
    Stay,
    Quit,
    Run(Vec<String>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Page {
    Home,
    Bench,
    /// The resolvers to test, or the one to trace.
    Resolvers {
        trace: bool,
    },
    Past,
    Stored,
    Time,
    Network,
}

/// A page as drawn: `body` scrolls to keep line `at` in sight, or to start with it when `top`.
struct View {
    /// The title, and what goes at the right end of its line.
    head: (String, String),
    body: Vec<String>,
    /// The command that does the same, at the end of the body.
    same: String,
    /// What the last key did, or what the line under the cursor is for.
    note: String,
    keys: String,
    at: usize,
    top: bool,
    paint: Paint,
}

impl View {
    /// The lines for a terminal of this size.
    fn fit(mut self, (window, rows): (usize, usize)) -> Vec<String> {
        let cols = progress::WIDTH.min(window.saturating_sub(1));
        self.body = self.body.into_iter().map(|l| progress::cut(l, cols)).collect();
        self.body.extend(fold(&self.same, window).iter().map(|l| self.paint.on(DIM, l)));
        let mut foot = vec![String::new()];
        foot.extend(crate::wrap_to(&self.note, cols).lines().flat_map(|l| fold(l, window)));
        // Under a full row, the keys would be copied along with it.
        if foot.last().is_some_and(|l| progress::width(l) == window) {
            foot.push(String::new());
        }
        foot.push(progress::cut(self.paint.on(DIM, &self.keys), cols));
        let (title, right) = self.head;
        let gap = cols.saturating_sub(progress::width(&title) + progress::width(&right)).max(2);
        let mut out = vec![progress::cut(format!("{title}{:gap$}{right}", ""), cols), String::new()];
        let room = rows.saturating_sub(out.len() + foot.len()).max(1);
        if self.body.len() <= room {
            out.extend(self.body);
        } else {
            // One line says how much is out of sight.
            let room = room.saturating_sub(1).max(1);
            let last = self.body.len() - room;
            let from = if self.top { self.at.min(last) } else { self.at.saturating_sub(room / 2).min(last) };
            let below = last - from;
            out.extend(self.body.into_iter().skip(from).take(room));
            let more = match (from, below) {
                (0, _) => format!("  {below} more below"),
                (_, 0) => format!("  {from} more above"),
                _ => format!("  {from} more above, {below} more below"),
            };
            out.push(progress::cut(more, cols));
        }
        out.extend(foot);
        out.truncate(rows);
        out
    }
}

/// One stored run, as the list shows it.
struct Past {
    id: String,
    when: String,
    verdict: String,
}

/// The settings of a benchmark. The Extended test has its own number of lookups, transport and address family.
#[derive(Clone)]
struct Setup {
    mode: Mode,
    /// Ids, in the order of the list.
    resolvers: Vec<String>,
    transports: [bool; 4],
    tests: [bool; 3],
    samples: u32,
    family: Family,
    checks: [bool; 6],
    lookups: u32,
    pace: Pacing,
    transport: usize,
    v6: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Field {
    Mode,
    Resolvers,
    Transports,
    Tests,
    Samples,
    Pace,
    Family,
    Check(usize),
    Start,
}

struct Menu {
    db: Option<PathBuf>,
    resolvers: Vec<Resolver>,
    runs: Vec<Past>,
    today: String,
    setup: Setup,
    all_servers: bool,
    ntp_samples: u32,
    nts: bool,
    /// The pages open, the one shown last, each with the line it is on.
    pages: Vec<(Page, usize)>,
    /// The option a line of tick boxes is on.
    option: usize,
    filter: String,
    typing: bool,
    /// The stored run shown: its id and its lines.
    stored: (String, Vec<String>),
    /// Asking whether to delete the run the list is on.
    deleting: bool,
    message: String,
}

impl Menu {
    fn new(db: Option<PathBuf>) -> Menu {
        Menu {
            db,
            resolvers: Vec::new(),
            runs: Vec::new(),
            today: String::new(),
            setup: Setup {
                mode: Mode::Accurate,
                resolvers: Vec::new(),
                transports: [true, false, false, false],
                tests: [true; 3],
                samples: 60,
                family: Family::V4,
                checks: CHECKS.map(|c| crate::DEFAULT_CHECKS.split(',').any(|d| d == c.0)),
                lookups: 5000,
                pace: Pacing::Standard,
                transport: 0,
                v6: false,
            },
            all_servers: false,
            ntp_samples: 4,
            nts: true,
            pages: vec![(Page::Home, 0)],
            option: 0,
            filter: String::new(),
            typing: false,
            stored: Default::default(),
            deleting: false,
            message: String::new(),
        }
    }

    /// Use the database for a moment. It isn't kept open, since the commands open it too.
    fn data<T>(&self, use_it: impl FnOnce(&Arc<AppState>) -> T) -> Result<T, String> {
        let app = AppState::open(self.db.clone(), false, recursa_engine::caps::Caps::BROWSER)
            .map_err(|e| format!("Couldn't open the database {e}"))?;
        let out = use_it(&app);
        app.close();
        Ok(out)
    }

    /// Read the resolvers and past runs.
    fn load(&mut self) {
        let read = self.data(|app| {
            let runs = app.store.list_runs(10_000);
            let runs = runs.iter().map(|r| Past {
                id: r.id.clone(),
                when: app.store.local_time(r.started_at),
                verdict: if r.status == "running" { "Didn't finish".into() } else { verdict(&r.summary) },
            });
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
            (app.resolvers(), runs.collect(), app.store.local_time(now))
        });
        match read {
            Ok((resolvers, runs, now)) => self.set(resolvers, runs, now),
            Err(e) => self.message = e,
        }
    }

    fn set(&mut self, mut resolvers: Vec<Resolver>, runs: Vec<Past>, now: String) {
        resolvers.sort_by_key(|r| group(r).0);
        if self.resolvers.is_empty() {
            self.setup.resolvers = defaults(&resolvers);
        }
        self.setup.resolvers.retain(|id| resolvers.iter().any(|r| r.id == *id));
        (self.resolvers, self.runs) = (resolvers, runs);
        self.today = now.get(..10).unwrap_or("").into();
    }

    /// A date and time, without the date when it is today.
    fn when(&self, when: &str) -> String {
        match when.split_once(' ') {
            Some((day, time)) if day == self.today => format!("today {time}"),
            _ => when.into(),
        }
    }

    fn page(&self) -> (Page, usize) {
        self.pages[self.pages.len() - 1]
    }

    fn go(&mut self, page: Page) -> Step {
        self.pages.push((page, 0));
        self.option = 0;
        self.filter.clear();
        Step::Stay
    }

    fn back(&mut self) -> Step {
        if self.pages.len() > 1 {
            self.pages.pop();
        }
        self.option = 0;
        Step::Stay
    }

    fn with_db(&self, args: &[String]) -> Vec<String> {
        let db = self.db.iter().flat_map(|p| ["--db".to_string(), p.display().to_string()]);
        db.chain(args.iter().cloned()).collect()
    }

    /// The command as it would be typed.
    fn line(&self, args: &[String]) -> String {
        let quoted = |a: &String| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() };
        let args: Vec<String> = self.with_db(args).iter().map(quoted).collect();
        format!("recursa {}", args.join(" "))
    }

    /// The resolvers the list shows.
    fn listed(&self) -> Vec<&Resolver> {
        let wanted = self.filter.to_lowercase();
        let has = |r: &Resolver| format!("{} {} {}", r.label(), address(r), r.id).to_lowercase().contains(&wanted);
        self.resolvers.iter().filter(|r| has(r)).collect()
    }

    /// The lines of the current page the cursor can be on.
    fn lines(&self) -> usize {
        match self.page().0 {
            Page::Home => 7,
            Page::Bench => self.setup.fields().len(),
            Page::Resolvers { .. } => self.listed().len(),
            Page::Past => self.runs.len(),
            // As far as it scrolls: the heading, the keys and the line that says how much is left take five.
            Page::Stored => {
                let rows = progress::size(&std::io::stdout()).map_or(24, |s| s.1);
                (self.stored.1.len() + 1).saturating_sub(rows.saturating_sub(5))
            }
            Page::Time | Page::Network => 4,
        }
    }

    fn key(&mut self, key: KeyCode) -> Step {
        self.message.clear();
        let (page, at) = self.page();
        if self.deleting {
            self.deleting = false;
            if key == KeyCode::Char('y') {
                self.delete(at);
            }
            return Step::Stay;
        }
        if self.typing {
            match key {
                KeyCode::Char(c) => self.filter.push(c),
                KeyCode::Backspace => drop(self.filter.pop()),
                KeyCode::Enter | KeyCode::Down => self.typing = false,
                KeyCode::Esc => {
                    self.typing = false;
                    self.filter.clear();
                }
                _ => {}
            }
            self.pages.last_mut().unwrap().1 = 0;
            return Step::Stay;
        }
        let last = self.lines().saturating_sub(1);
        let to = match key {
            KeyCode::Up | KeyCode::Char('k') => at.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') if page != Page::Stored || key == KeyCode::Down => at + 1,
            KeyCode::PageUp => at.saturating_sub(10),
            KeyCode::PageDown => at + 10,
            KeyCode::Home => 0,
            KeyCode::End => last,
            KeyCode::Esc if page != Page::Home => return self.back(),
            KeyCode::Char('q') => return Step::Quit,
            _ => return self.press(page, at, key),
        };
        self.pages.last_mut().unwrap().1 = to.min(last);
        self.option = 0;
        Step::Stay
    }

    /// A key that isn't about moving between lines.
    fn press(&mut self, page: Page, at: usize, key: KeyCode) -> Step {
        let run = |args: &[&str]| Step::Run(args.iter().map(|a| a.to_string()).collect());
        let turn = match key {
            KeyCode::Left => -1,
            KeyCode::Right => 1,
            _ => 0,
        };
        let enter = matches!(key, KeyCode::Enter | KeyCode::Char(' '));
        match page {
            Page::Home if key == KeyCode::Enter => match at {
                0 => self.go(Page::Bench),
                1 => self.go(Page::Past),
                2 => self.go(Page::Resolvers { trace: false }),
                3 => self.go(Page::Time),
                4 => self.go(Page::Network),
                5 => run(&["serve"]),
                _ => Step::Quit,
            },
            Page::Bench => {
                let field = self.setup.fields()[at];
                if key == KeyCode::Char('s') || (field == Field::Start && enter) {
                    if self.setup.problem(&self.resolvers).is_some() {
                        // The Start line says what is missing.
                        self.pages.last_mut().unwrap().1 = self.lines() - 1;
                        return Step::Stay;
                    }
                    return Step::Run(self.setup.args(&defaults(&self.resolvers)));
                }
                if field == Field::Resolvers && (enter || turn > 0) {
                    return self.go(Page::Resolvers { trace: false });
                }
                let options = self.setup.options(field).len();
                if turn != 0 && options > 0 {
                    if self.setup.ticks(field) {
                        self.option = self.option.saturating_add_signed(turn).min(options - 1);
                    } else {
                        self.setup.turn(field, turn);
                    }
                } else if enter && self.setup.ticks(field) {
                    self.setup.tick(field, self.option);
                }
                Step::Stay
            }
            Page::Resolvers { trace } => {
                let ids: Vec<(String, bool)> = self.listed().iter().map(|r| (r.id.clone(), r.group != "legacy")).collect();
                match key {
                    KeyCode::Char('/') => {
                        self.filter.clear();
                        self.typing = true;
                    }
                    KeyCode::Enter if trace => {
                        if let Some((id, _)) = ids.get(at) {
                            return run(&["trace", id]);
                        }
                    }
                    KeyCode::Enter => return self.back(),
                    KeyCode::Char(' ') if !trace => {
                        if let Some((id, _)) = ids.get(at) {
                            let on = !self.setup.resolvers.contains(id);
                            self.choose(|i| i == id, on);
                        }
                    }
                    // Like the app, "all" leaves out the services that are being retired.
                    KeyCode::Char('a') if !trace => self.choose(|i| ids.iter().any(|(id, current)| id == i && *current), true),
                    KeyCode::Char('n') if !trace => self.choose(|i| ids.iter().any(|(id, _)| id == i), false),
                    _ => {}
                }
                Step::Stay
            }
            Page::Past if !self.runs.is_empty() => {
                match key {
                    KeyCode::Enter => {
                        let id = self.runs[at].id.clone();
                        let body = self.data(|app| app.store.get_run(&id));
                        match body.map(|b| b.and_then(|b| serde_json::from_str::<Value>(&b).ok())) {
                            Ok(Some(run)) => {
                                let past = &self.runs[at];
                                let paint = Paint(!anstyle_query::no_color());
                                self.stored = (id, stored(&run, &past.verdict, &self.when(&past.when), paint));
                                return self.go(Page::Stored);
                            }
                            Ok(None) => self.message = "That run can't be read.".into(),
                            Err(e) => self.message = e,
                        }
                    }
                    KeyCode::Char('d') | KeyCode::Delete => self.deleting = true,
                    _ => {}
                }
                Step::Stay
            }
            Page::Stored => {
                if let KeyCode::Char(c @ ('c' | 'j')) = key {
                    self.message = self.export(c == 'c');
                }
                Step::Stay
            }
            Page::Time => {
                match at {
                    0 if turn != 0 => self.all_servers = turn > 0,
                    1 if turn != 0 => self.ntp_samples = turned(&NTP_SAMPLES, self.ntp_samples, turn),
                    2 if enter => self.nts = !self.nts,
                    _ if key == KeyCode::Char('s') || (at == 3 && enter) => return Step::Run(self.ntp_args()),
                    _ => {}
                }
                Step::Stay
            }
            Page::Network if key == KeyCode::Enter => match at {
                0 => run(&["check"]),
                1 => run(&["leak"]),
                2 => self.go(Page::Resolvers { trace: true }),
                _ => run(&["calibrate"]),
            },
            _ => Step::Stay,
        }
    }

    /// Put the resolvers `which` names in the selection, or take them out.
    fn choose(&mut self, which: impl Fn(&str) -> bool, on: bool) {
        let chosen = std::mem::take(&mut self.setup.resolvers);
        let ids = self.resolvers.iter().map(|r| r.id.clone());
        self.setup.resolvers = ids.filter(|id| if which(id.as_str()) { on } else { chosen.contains(id) }).collect();
    }

    fn delete(&mut self, at: usize) {
        let id = self.runs[at].id.clone();
        match self.data(|app| app.store.delete_run(&id)) {
            Ok(_) => {
                self.runs.remove(at);
                self.pages.last_mut().unwrap().1 = at.min(self.runs.len().saturating_sub(1));
                self.message = "Run deleted.".into();
            }
            Err(e) => self.message = e,
        }
    }

    /// Save the run shown to the current folder, and say where it went.
    fn export(&self, csv: bool) -> String {
        let file = match self.data(|app| app.export(&self.stored.0, csv)) {
            Ok(Some(file)) => file,
            Ok(None) => return "That run can't be read.".into(),
            Err(e) => return e,
        };
        let path = std::env::current_dir().unwrap_or_default().join(file.filename);
        match std::fs::write(&path, file.body) {
            Ok(()) => format!("Saved {}", path.display()),
            Err(e) => format!("Couldn't save {}: {e}", path.display()),
        }
    }

    fn ntp_args(&self) -> Vec<String> {
        let mut v = vec!["ntp".to_string()];
        if self.all_servers {
            v.push("--all".into());
        }
        if self.ntp_samples != NTP_SAMPLES[0] {
            v.extend(["--samples".into(), self.ntp_samples.to_string()]);
        }
        if !self.nts {
            v.push("--no-nts".into());
        }
        v
    }

    fn view(&self, paint: Paint) -> View {
        let (page, at) = self.page();
        // The line the cursor is on has a mark as well as a colour.
        let row = |i: usize, text: &str| {
            if i == at { format!("{} {}", paint.on(ACCENT, "›"), paint.on(BOLD, text)) } else { format!("  {text}") }
        };
        // A setting: its name, then what it is set to.
        let setting = |i: usize, name: &str, value: &str| format!("{}{value}", row(i, &format!("{name:<LABEL$}")));
        let same_as = |args: &[String]| format!("  {:<LABEL$}  {}", "Same as", self.line(args));
        let count = self.setup.resolvers.len();
        let mut body: Vec<String> = Vec::new();
        let (mut mark, mut help, mut same) = (at, String::new(), String::new());
        let (title, right, keys): (&str, String, String) = match page {
            Page::Home => {
                let runs = match self.runs.first() {
                    Some(r) => format!("{} saved, last one {}", self.runs.len(), self.when(&r.when)),
                    None => "None yet".into(),
                };
                for (i, (name, about)) in [
                    ("Benchmark", "Measure and compare resolvers".to_string()),
                    ("Past runs", runs),
                    ("Resolvers", format!("{} in the list, {count} selected", self.resolvers.len())),
                    ("Time", "Check NTP servers".into()),
                    ("Network checks", "Port 53, DNS leak, trace".into()),
                    ("Open in browser", "The full interface, on this computer".into()),
                    ("Quit", String::new()),
                ]
                .iter()
                .enumerate()
                {
                    body.push(setting(i, name, &paint.on(DIM, about)));
                }
                let system = self.resolvers.iter().find(|r| r.group == "system").and_then(Resolver::any_ip);
                (
                    concat!("Recursa ", env!("CARGO_PKG_VERSION")),
                    system.map_or(String::new(), |ip| format!("System resolver {ip}")),
                    "↑↓ move   Enter open   q quit".into(),
                )
            }
            Page::Bench => {
                let s = &self.setup;
                for (i, field) in s.fields().into_iter().enumerate() {
                    if matches!(field, Field::Resolvers | Field::Check(0) | Field::Start) {
                        body.push(String::new());
                    }
                    if i == at {
                        mark = body.len();
                    }
                    let options = s.options(field);
                    let value: String = if s.ticks(field) {
                        let on = |n: usize| if i == at && n == self.option && options.len() > 1 { "›" } else { " " };
                        let each = options.iter().enumerate();
                        each.map(|(n, (name, ticked))| format!(" {}{} {name}", on(n), tick(*ticked))).collect()
                    } else {
                        choice(&options)
                    };
                    match field {
                        Field::Mode => {
                            body.push(setting(i, "Mode", &value));
                            body.push(paint.on(DIM, &format!("  {:<LABEL$}  {}", "", s.about())));
                        }
                        Field::Resolvers => {
                            body.push(setting(i, "Resolvers", &format!("  {count} selected   {}", paint.on(DIM, "Enter to choose"))));
                        }
                        Field::Transports if s.mode == Mode::Extended => body.push(setting(i, "Transport", &value)),
                        Field::Transports => body.push(setting(i, "Transports", &value)),
                        Field::Tests => body.push(setting(i, "Tests", &value)),
                        Field::Samples if s.mode == Mode::Extended => body.push(setting(i, "Lookups each", &value)),
                        Field::Samples => body.push(setting(i, "Queries per test", &value)),
                        Field::Pace => body.push(setting(i, "Pace", &value)),
                        Field::Family => body.push(setting(i, "Address family", &value)),
                        Field::Check(n) => {
                            body.push(setting(i, if n == 0 { "Also check" } else { "" }, &value));
                            if i == at {
                                help = CHECKS[n].2.into();
                            }
                        }
                        Field::Start => {
                            let cost = s.problem(&self.resolvers).unwrap_or_else(|| s.cost(&self.resolvers));
                            body.push(setting(i, "Start", &format!("  {}", paint.on(DIM, &cost))));
                        }
                    }
                }
                if s.problem(&self.resolvers).is_none() {
                    same = same_as(&s.args(&defaults(&self.resolvers)));
                }
                ("Benchmark", "Esc back".into(), "↑↓ move   ←→ change   Space tick   s start   Esc back".into())
            }
            Page::Resolvers { trace } => {
                let mut last = "";
                for (i, r) in self.listed().into_iter().enumerate() {
                    if group(r).1 != last {
                        last = group(r).1;
                        body.push(paint.on(DIM, &format!("  {last}")));
                    }
                    if i == at {
                        mark = body.len();
                    }
                    let box_ = if trace { "" } else { tick(self.setup.resolvers.contains(&r.id)) };
                    let name = format!("{:<21} {:<24}", shorten(&r.provider, 21), shorten(&r.variant, 24));
                    body.push(format!("{} {}", row(i, &format!("{box_} {name}")), paint.on(DIM, &address(r))));
                }
                if body.is_empty() {
                    body.push(format!("  Nothing matches \"{}\".", self.filter));
                }
                let keys = match (self.typing, trace) {
                    (true, _) => format!("Find: {}▏   Enter keep   Esc clear", self.filter),
                    (_, true) => "↑↓ move   / find   Enter trace   Esc back".into(),
                    _ => "↑↓ move   Space tick   a all   n none   / find   Enter done".into(),
                };
                let title = if trace { "Trace the route to a resolver" } else { "Resolvers" };
                (title, if trace { "Esc back".into() } else { format!("{count} selected   Esc back") }, keys)
            }
            Page::Past => {
                for (i, r) in self.runs.iter().enumerate() {
                    body.push(setting(i, &self.when(&r.when), &r.verdict));
                }
                if body.is_empty() {
                    body.push("  No runs yet. Start one from Benchmark.".into());
                }
                let keys = if self.deleting {
                    "Delete this run? y yes   any other key no"
                } else {
                    "↑↓ move   Enter show   d delete   Esc back"
                };
                ("Past runs", "Esc back".into(), keys.into())
            }
            Page::Stored => {
                body.clone_from(&self.stored.1);
                ("Past run", "Esc back".into(), "↑↓ scroll   c save as CSV   j save as JSON   Esc back".into())
            }
            Page::Time => {
                body.push(setting(
                    0,
                    "Servers",
                    &choice(&[("Short list".into(), !self.all_servers), ("Every server".into(), self.all_servers)]),
                ));
                let samples = NTP_SAMPLES.map(|n| (n.to_string(), n == self.ntp_samples));
                body.push(setting(1, "Queries each", &choice(&samples)));
                body.push(setting(2, "Also check", &format!("  {} Encrypted time (NTS)", tick(self.nts))));
                body.push(String::new());
                if at == 3 {
                    mark = body.len();
                }
                // Eight seconds between queries, and a few for the rest.
                let about = about(f64::from(self.ntp_samples) * 8000.0);
                body.push(setting(3, "Start", &format!("  {}", paint.on(DIM, &about))));
                same = same_as(&self.ntp_args());
                ("Time", "Esc back".into(), "↑↓ move   ←→ change   Space tick   s start   Esc back".into())
            }
            Page::Network => {
                for (i, (name, about)) in [
                    ("Port 53", "Whether your network answers for other resolvers"),
                    ("DNS leak", "Which servers really look names up for you"),
                    ("Trace", "The route to a resolver"),
                    ("Timing", "How much delay this computer adds to a measurement"),
                ]
                .iter()
                .enumerate()
                {
                    body.push(setting(i, name, &paint.on(DIM, about)));
                }
                ("Network checks", "Esc back".into(), "↑↓ move   Enter run   Esc back".into())
            }
        };
        let head = (paint.on(BOLD, title), paint.on(DIM, &right));
        let note = if self.message.is_empty() { help } else { self.message.clone() };
        View { head, body, same, note, keys, at: mark, top: page == Page::Stored, paint }
    }
}

impl Setup {
    fn fields(&self) -> Vec<Field> {
        use Field::{Check, Pace, Resolvers, Samples, Start, Tests, Transports};
        if self.mode == Mode::Extended {
            return vec![Field::Mode, Resolvers, Transports, Samples, Pace, Field::Family, Start];
        }
        let checks = (0..CHECKS.len()).map(Check);
        [Field::Mode, Resolvers, Transports, Tests, Samples, Field::Family].into_iter().chain(checks).chain([Start]).collect()
    }

    /// Whether the setting is tick boxes, not one choice of several.
    fn ticks(&self, field: Field) -> bool {
        matches!(field, Field::Tests | Field::Check(_)) || (field == Field::Transports && self.mode != Mode::Extended)
    }

    /// What the setting offers, and which of it is on.
    fn options(&self, field: Field) -> Vec<(String, bool)> {
        let extended = self.mode == Mode::Extended;
        let on = |name: &str, on: bool| (name.to_string(), on);
        match field {
            Field::Mode => MODES.map(|(m, name, _)| on(name, m == self.mode)).into(),
            Field::Transports if extended => TRANSPORTS.iter().enumerate().map(|(i, t)| on(t.1, i == self.transport)).collect(),
            Field::Transports => TRANSPORTS.iter().zip(self.transports).map(|(t, v)| on(t.1, v)).collect(),
            Field::Tests => TESTS.iter().zip(self.tests).map(|(t, v)| on(t.1, v)).collect(),
            Field::Samples if extended => LOOKUPS.map(|n| (commas(n.into()), n == self.lookups)).into(),
            Field::Samples => SAMPLES.map(|n| (n.to_string(), n == self.samples)).into(),
            Field::Pace => PACES.map(|(p, name)| (format!("{name}, {} ms", p.gap_ms()), p == self.pace)).into(),
            Field::Family if extended => vec![on("IPv4", !self.v6), on("IPv6", self.v6)],
            Field::Family => FAMILIES.map(|(f, name, _)| on(name, f == self.family)).into(),
            Field::Check(n) => vec![on(CHECKS[n].1, self.checks[n])],
            Field::Resolvers | Field::Start => Vec::new(),
        }
    }

    /// Go to the next choice, or the one before.
    fn turn(&mut self, field: Field, by: isize) {
        let extended = self.mode == Mode::Extended;
        match field {
            Field::Mode => self.mode = turned(&MODES.map(|m| m.0), self.mode, by),
            Field::Transports => self.transport = turned(&[0, 1, 2, 3], self.transport, by),
            Field::Samples if extended => self.lookups = turned(&LOOKUPS, self.lookups, by),
            Field::Samples => self.samples = turned(&SAMPLES, self.samples, by),
            Field::Pace => self.pace = turned(&PACES.map(|p| p.0), self.pace, by),
            Field::Family if extended => self.v6 = by > 0,
            Field::Family => self.family = turned(&FAMILIES.map(|f| f.0), self.family, by),
            _ => {}
        }
    }

    fn tick(&mut self, field: Field, option: usize) {
        match field {
            Field::Transports => self.transports[option] = !self.transports[option],
            Field::Tests => self.tests[option] = !self.tests[option],
            Field::Check(n) => {
                self.checks[n] = !self.checks[n];
                // The blocking checks are part of the capability probes.
                match n {
                    0 if !self.checks[0] => self.checks[1..4].fill(false),
                    1..4 if self.checks[n] => self.checks[0] = true,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn about(&self) -> &'static str {
        MODES.iter().find(|m| m.0 == self.mode).map_or("", |m| m.2)
    }

    fn chosen<'a>(&self, all: &'a [Resolver]) -> Vec<&'a Resolver> {
        all.iter().filter(|r| self.resolvers.contains(&r.id)).collect()
    }

    /// Why this can't run, if it can't.
    fn problem(&self, all: &[Resolver]) -> Option<String> {
        let chosen = self.chosen(all);
        if self.mode == Mode::Extended {
            if !(2..=4).contains(&chosen.len()) {
                return Some(format!("Choose two to four resolvers. {} selected.", chosen.len()));
            }
            let (id, name) = TRANSPORTS[self.transport];
            if let Some(r) = chosen.iter().find(|r| !offers(r, id)) {
                return Some(format!("{} doesn't offer {name}.", r.label()));
            }
            let missing = chosen.iter().find(|r| r.primary(self.v6).is_none())?;
            return Some(format!("{} has no {} address.", missing.label(), if self.v6 { "IPv6" } else { "IPv4" }));
        }
        let problem = if chosen.is_empty() {
            "Choose at least one resolver."
        } else if self.transports == [false; 4] {
            "Choose at least one transport."
        } else if self.tests == [false; 3] {
            "Choose at least one test."
        } else if self.targets(&chosen) > 0 {
            return None;
        } else {
            let family = match self.family {
                Family::V4 => "IPv4",
                Family::V6 => "IPv6",
                Family::Both => "IP",
            };
            let reachable = |r: &&Resolver| {
                self.family != Family::V6 && r.primary(false).is_some() || self.family != Family::V4 && r.primary(true).is_some()
            };
            if !chosen.iter().any(reachable) {
                return Some(format!("None of these resolvers has an {family} address."));
            }
            let names: Vec<_> = TRANSPORTS.iter().zip(self.transports).filter(|t| t.1).map(|(t, _)| t.1).collect();
            let over = if self.family == Family::V6 { " over IPv6" } else { "" };
            return Some(format!("None of these resolvers offers {}{over}.", names.join(" or ")));
        };
        Some(problem.into())
    }

    /// The endpoints a run would measure.
    fn targets(&self, chosen: &[&Resolver]) -> usize {
        let each = |r: &&Resolver| {
            let transports = TRANSPORTS.iter().zip(self.transports).filter(|(t, on)| *on && offers(r, t.0)).count();
            // One that only speaks encrypted DNS is measured over that when it isn't chosen.
            let transports = if r.udp { transports } else { transports.max(1) };
            let families = match self.family {
                Family::V4 => vec![false],
                Family::V6 => vec![true],
                Family::Both => vec![false, true],
            };
            transports * families.iter().filter(|v6| r.primary(**v6).is_some()).count()
        };
        chosen.iter().map(each).sum()
    }

    /// What the run takes: its time, queries and targets.
    fn cost(&self, all: &[Resolver]) -> String {
        let chosen = self.chosen(all);
        let extended = self.mode == Mode::Extended;
        let targets = if extended { chosen.len() } else { self.targets(&chosen) };
        let mut c = RunConfig::with_resolvers(self.resolvers.clone());
        (c.mode, c.pace, c.samples) = (self.mode, self.pace, if extended { self.lookups } else { self.samples });
        c.tests = TESTS.iter().zip(self.tests).filter(|t| t.1).filter_map(|(t, _)| serde_json::from_value(t.0.into()).ok()).collect();
        crate::set_checks(&mut c, &self.checked());
        let time = progress::estimates(&c, chosen.len(), targets).iter().map(|p| p.1).sum();
        let queries = targets * if extended { self.lookups as usize } else { c.tests.len() * self.samples as usize + 11 };
        let of = if targets == 1 { "target" } else { "targets" };
        format!("{} · {} queries · {targets} {of}", about(time), commas(queries as u64))
    }

    fn checked(&self) -> Vec<String> {
        CHECKS.iter().zip(self.checks).filter(|c| c.1).map(|c| c.0.0.to_string()).collect()
    }

    /// The command that runs this, leaving out what it does anyway.
    fn args(&self, defaults: &[String]) -> Vec<String> {
        let on = |names: &[(&str, &str)], ticked: &[bool]| {
            let names = names.iter().zip(ticked).filter(|n| *n.1).map(|n| n.0.0);
            names.collect::<Vec<_>>().join(",")
        };
        let mut v = vec!["run".to_string()];
        let mut set = |name: &str, value: String, default: &str| {
            if value != default {
                v.extend([name.to_string(), value]);
            }
        };
        set("--resolvers", self.resolvers.join(","), &defaults.join(","));
        if self.mode == Mode::Extended {
            set("--transports", TRANSPORTS[self.transport].0.into(), "udp");
            set("--family", if self.v6 { "v6" } else { "v4" }.into(), "v4");
            set("--samples", self.lookups.to_string(), "5000");
            let pace = PACES.iter().find(|p| p.0 == self.pace).map_or("", |p| p.1);
            set("--pace", pace.to_lowercase(), "standard");
            v.insert(1, "--extended".into());
            return v;
        }
        set("--transports", on(&TRANSPORTS, &self.transports), "udp");
        set("--tests", on(&TESTS, &self.tests), "cached,uncached,tld");
        set("--samples", self.samples.to_string(), "60");
        set("--family", FAMILIES.iter().find(|f| f.0 == self.family).map_or("", |f| f.2).into(), "v4");
        let checks = self.checked();
        if checks.is_empty() {
            v.push("--latency-only".into());
        } else {
            set("--checks", checks.join(","), crate::DEFAULT_CHECKS);
        }
        if self.mode == Mode::Quick {
            v.insert(1, "--quick".into());
        }
        v
    }
}

const MODES: [(Mode, &str, &str); 3] = [
    (Mode::Accurate, "Accurate", "One query in flight per resolver, sent 4 ms apart"),
    (Mode::Quick, "Quick", "Up to 8 queries in flight: faster, slightly noisier"),
    (Mode::Extended, "Extended", "Two to four resolvers, the same names, thousands of times"),
];
const PACES: [(Pacing, &str); 3] = [(Pacing::Fast, "Fast"), (Pacing::Standard, "Standard"), (Pacing::Thorough, "Thorough")];
const FAMILIES: [(Family, &str, &str); 3] = [(Family::V4, "IPv4", "v4"), (Family::V6, "IPv6", "v6"), (Family::Both, "Both", "both")];

/// The choice after `now`, or before it. Stops at the ends.
fn turned<T: Copy + PartialEq>(all: &[T], now: T, by: isize) -> T {
    let at = all.iter().position(|x| *x == now).unwrap_or(0);
    all[at.saturating_add_signed(by).min(all.len() - 1)]
}

fn defaults(all: &[Resolver]) -> Vec<String> {
    all.iter().filter(|r| r.default).map(|r| r.id.clone()).collect()
}

/// Where a resolver goes in the list, and the heading it goes under.
fn group(r: &Resolver) -> (u8, &'static str) {
    match r.group.as_str() {
        "system" => (0, "Your network"),
        "custom" => (1, "Added by you"),
        _ => (2, "Public resolvers"),
    }
}

fn address(r: &Resolver) -> String {
    r.any_ip().map_or(String::new(), |ip| ip.to_string())
}

fn offers(r: &Resolver, transport: &str) -> bool {
    match transport {
        "dot" => r.dot.is_some(),
        "doh" => r.doh.is_some(),
        _ => r.udp,
    }
}

fn tick(on: bool) -> &'static str {
    if on { "[x]" } else { "[ ]" }
}

/// Choices in a row, with marks around the one that is set.
fn choice(options: &[(String, bool)]) -> String {
    options.iter().map(|(name, on)| if *on { format!("‹ {name} ›") } else { format!("  {name}  ") }).collect()
}

fn shorten(text: &str, most: usize) -> String {
    progress::cut(text.into(), most)
}

/// A time to expect, in round figures.
fn about(ms: f64) -> String {
    let minutes = (ms / 60_000.0).round();
    if ms < 55_000.0 {
        format!("about {} s", ((ms / 10_000.0).ceil() * 10.0))
    } else {
        format!("about {}", progress::span(minutes.max(1.0) * 60_000.0))
    }
}

/// 1080 as 1,080.
fn commas(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// What a stored run found, from its summary.
fn verdict(summary: &Value) -> String {
    let best = &summary["best"];
    match (summary["verdict"].as_str(), best["label"].as_str(), best["tied_with"].as_str()) {
        (Some(extended), ..) => format!("Extended: {extended}"),
        (_, Some(name), Some(tied)) => format!("{name} tied with {tied} for fastest"),
        (_, Some(name), None) => format!("{name} was fastest of {}", summary["resolvers"].as_u64().unwrap_or(0)),
        _ => "No resolver to recommend".into(),
    }
}

/// A stored run's results, from its JSON.
fn stored(run: &Value, verdict: &str, when: &str, paint: Paint) -> Vec<String> {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let targets = run["targets"].as_array().map_or(&[][..], |v| v);
    let several = targets.iter().any(|t| (&t["transport"], &t["family"]) != (&targets[0]["transport"], &targets[0]["family"]));
    let name = |t: &Value| {
        let mut name = format!("{} {}", text(&t["provider"]), text(&t["variant"])).trim().to_string();
        if several {
            let transport = text(&t["transport"]);
            let via = TRANSPORTS.iter().find(|x| x.0 == transport).map_or("", |x| x.1);
            name = format!("{} {via}{}", shorten(&name, 23), if t["family"] == "v6" { "·v6" } else { "" });
        }
        shorten(&name, 30)
    };
    let number = |v: &Value| v.as_f64().map_or("—".into(), |n| format!("{n:.1}"));
    let percent = |n: f64| if n == 0.0 { "0%".into() } else { format!("{n:.1}%") };
    let mode = match run["config"]["mode"].as_str() {
        Some("extended") => "Extended test",
        Some("quick") => "Quick test",
        _ => "Accurate test",
    };
    let took = run["finished_at"].as_i64().zip(run["started_at"].as_i64()).map(|(end, start)| progress::span((end - start) as f64));
    let mut out: Vec<String> = crate::wrap(verdict).lines().map(|l| paint.on(BOLD, l)).collect();
    out.push(format!(
        "{mode}, {when}{}{}",
        took.map_or(String::new(), |t| format!(", {t}")),
        if run["status"] == "done" { "" } else { ", stopped early" }
    ));
    out.push(String::new());

    if let Some(rows) = run["extended"]["result"]["rows"].as_array() {
        out.push(paint.on(DIM, &format!("{:<30} {:>8} {:>8} {:>7}", "times in ms", "median", "p95", "lost")));
        for r in rows {
            let t = r["t"].as_u64().and_then(|i| targets.get(i as usize)).unwrap_or(&Value::Null);
            let lost = r["loss_pct"].as_f64().map_or("—".into(), percent);
            out.push(format!("{:<30} {:>8} {:>8} {lost:>7}", name(t), number(&r["p50"]), number(&r["p95"])));
        }
    } else {
        let tests: Vec<_> = TESTS.iter().filter(|t| targets.iter().any(|x| x["stats"][t.0].is_object())).collect();
        let titles: String = tests.iter().map(|t| format!(" {:>11}", t.1.to_lowercase().replace("tld", "TLD"))).collect();
        out.push(paint.on(DIM, &format!("{:<30} {:>6}{titles}", "times in ms", "score")));
        let mut rows: Vec<_> = targets.iter().map(|t| (bench::stored_composite(&t["stats"]), t)).collect();
        rows.sort_by(|a, b| a.0.unwrap_or(f64::MAX).total_cmp(&b.0.unwrap_or(f64::MAX)));
        for (score, t) in rows {
            if t["state"] != "ready" {
                out.push(format!("{:<30} {}", name(t), text(&t["reason"])));
                continue;
            }
            let cell = |k: &str| format!("{}/{}", number(&t["stats"][k]["p50"]), number(&t["stats"][k]["p95"]));
            let cells: String = tests.iter().map(|k| format!(" {:>11}", cell(k.0))).collect();
            out.push(format!("{:<30} {:>6}{cells}", name(t), score.map_or("—".into(), |s| format!("{s:.1}"))));
        }
        out.push(paint.on(DIM, "Each test shows the median and the 95th percentile."));
    }
    let checks = crate::checks_table(run);
    if let [head, rows @ ..] = &checks[..] {
        out.extend([String::new(), paint.on(DIM, head)]);
        out.extend(rows.iter().cloned());
    }
    for n in run["notes"].as_array().into_iter().flatten() {
        out.push(String::new());
        let warning = if n["level"] == "warn" { "Warning: " } else { "" };
        out.extend(crate::wrap(&format!("{warning}{}", text(&n["text"]))).lines().map(String::from));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn menu() -> Menu {
        let mut m = Menu::new(None);
        let mut all = recursa_engine::catalog::builtin();
        all.extend(recursa_engine::catalog::system_entries(&["192.168.1.1".parse().unwrap()]));
        let run = |n: usize| Past { id: n.to_string(), when: format!("2026-01-{:02} 14:05", 31 - n), verdict: "A was fastest of 2".into() };
        m.set(all, (0..30).map(run).collect(), "2026-01-31 15:00".into());
        m
    }

    /// Press keys: a letter for itself, and these for the rest.
    fn press(m: &mut Menu, keys: &str) -> Step {
        let mut last = Step::Stay;
        for c in keys.chars() {
            last = m.key(match c {
                '↑' => KeyCode::Up,
                '↓' => KeyCode::Down,
                '←' => KeyCode::Left,
                '→' => KeyCode::Right,
                '⏎' => KeyCode::Enter,
                '⎋' => KeyCode::Esc,
                c => KeyCode::Char(c),
            });
        }
        last
    }

    fn command(step: Step) -> String {
        match step {
            Step::Run(args) => {
                let parsed = crate::Cli::try_parse_from(std::iter::once("recursa".to_string()).chain(args.clone()));
                assert!(parsed.is_ok(), "{args:?} isn't a command");
                args.join(" ")
            }
            _ => panic!("nothing was started"),
        }
    }

    #[test]
    fn a_benchmark_left_as_it_is_runs_the_plain_command() {
        assert_eq!(command(press(&mut menu(), "⏎s")), "run");
        assert_eq!(command(press(&mut menu(), "⏎→s")), "run --quick");
    }

    #[test]
    fn every_setting_reaches_the_command() {
        // Two resolvers, DoT as well, no TLD test, 100 queries, IPv6.
        let keys = "⏎↓⏎n↓ ↓↓↓ ⏎↓→→ ↓→→ ↓→↓→s";
        let run = "run --resolvers cloudflare,google --transports udp,dot --tests cached,uncached --samples 100 --family v6";
        assert_eq!(command(press(&mut menu(), keys)), run);
        // The blocking checks go when capabilities do, and with CDN gone too only speed is left.
        assert_eq!(command(press(&mut menu(), "⏎↓↓↓↓↓↓ ↓↓↓↓ s")), "run --latency-only");
        assert_eq!(command(press(&mut menu(), "⏎↓↓↓↓↓↓↓↓↓ s")), "run --checks capabilities,malware,ads,adult,cdn");
    }

    #[test]
    fn a_run_with_nothing_to_measure_says_what_is_missing() {
        let mut m = menu();
        let system = m.resolvers.iter().find(|r| address(r) == "192.168.1.1").unwrap().id.clone();
        m.setup.resolvers = [system].into();
        assert_eq!(m.setup.problem(&m.resolvers), None);
        m.setup.transports = [false, false, true, true];
        assert_eq!(m.setup.problem(&m.resolvers).unwrap(), "None of these resolvers offers DoT or DoH.");
        m.setup.family = Family::V6;
        assert_eq!(m.setup.problem(&m.resolvers).unwrap(), "None of these resolvers has an IPv6 address.");
    }

    #[test]
    fn extended_has_its_own_settings_and_limits() {
        let mut m = menu();
        assert!(matches!(press(&mut m, "⏎→→s"), Step::Stay));
        assert!(m.view(Paint(false)).fit((80, 24)).join("\n").contains("Choose two to four resolvers."));
        press(&mut m, "⎋⏎↓⏎n↓ ↓↓↓ ⏎");
        assert_eq!(command(press(&mut m, "s")), "run --extended --resolvers cloudflare,google");
        let run = "run --extended --resolvers cloudflare,google --transports tcp --family v6 --samples 10000 --pace fast";
        assert_eq!(command(press(&mut m, "↓→↓→↓←↓→s")), run);
    }

    #[test]
    fn the_other_pages_run_their_commands() {
        assert_eq!(command(press(&mut menu(), "↓↓↓⏎s")), "ntp");
        assert_eq!(command(press(&mut menu(), "↓↓↓⏎→↓→↓ s")), "ntp --all --samples 8 --no-nts");
        assert_eq!(command(press(&mut menu(), "↓↓↓↓⏎⏎")), "check");
        assert_eq!(command(press(&mut menu(), "↓↓↓↓⏎↓⏎")), "leak");
        assert_eq!(command(press(&mut menu(), "↓↓↓↓⏎↓↓⏎/google⏎⏎")), "trace google");
        assert_eq!(command(press(&mut menu(), "↓↓↓↓⏎↓↓↓⏎")), "calibrate");
        assert_eq!(command(press(&mut menu(), "↓↓↓↓↓⏎")), "serve");
        assert!(matches!(press(&mut menu(), "↓↓↓↓↓↓⏎"), Step::Quit));
    }

    #[test]
    fn a_run_is_deleted_only_on_y() {
        let mut m = menu();
        press(&mut m, "↓⏎d");
        assert!(m.deleting);
        press(&mut m, "n");
        assert!(!m.deleting);
        assert_eq!(m.runs.len(), 30);
    }

    #[test]
    fn every_page_fits_its_terminal_and_keeps_its_keys_in_sight() {
        for keys in ["", "⏎", "⏎→", "⏎→→", "⏎↓⏎", "⏎↓⏎/zzz", "↓⏎", "↓⏎d", "↓↓↓⏎", "↓↓↓↓⏎"]
        {
            for size in [(80, 24), (60, 12), (120, 50)] {
                let mut m = menu();
                press(&mut m, keys);
                for _ in 0..m.lines().max(1) {
                    let lines = m.view(Paint(true)).fit(size);
                    assert!(lines.len() <= size.1, "{keys} {size:?}");
                    assert!(lines.iter().all(|l| progress::width(l) <= size.0), "{keys} {size:?} {lines:#?}");
                    assert_eq!(lines[1], "", "{keys} {size:?}");
                    if !m.typing && !m.deleting && m.lines() > 0 {
                        assert!(lines.iter().any(|l| l.contains('›')), "{keys} {size:?} {lines:#?}");
                        press(&mut m, "↓");
                    }
                }
            }
        }
        // At the usual size the benchmark shows everything at once.
        let mut m = menu();
        press(&mut m, "⏎");
        assert!(!m.view(Paint(false)).fit((80, 24)).iter().any(|l| l.contains("more below")));
    }

    #[test]
    fn a_long_command_and_a_long_path_show_whole() {
        let mut m = menu();
        m.db = Some(PathBuf::from("d".repeat(150)));
        press(&mut m, "⏎");
        m.message = format!("Saved /{}/run.csv", "x".repeat(150));
        for cols in [60, 80, 100] {
            let shown = rows(&m.view(Paint(false)).fit((cols, 40)), cols);
            assert!(shown.contains(&format!("recursa --db {} run\x1b[K\r\n", "d".repeat(150))), "{cols} {shown}");
            assert!(shown.contains(&format!("/{}/run.csv\x1b[K\r\n", "x".repeat(150))), "{cols} {shown}");
        }
        m.message = format!("Saved /{}/run.csv", "x".repeat(71));
        let shown = rows(&m.view(Paint(false)).fit((80, 40)), 80);
        assert!(shown.contains("/run.csv\r\n\x1b[K\r\n"), "{shown}");
        // A full row with an empty one after it doesn't lose its end, or the empty one.
        assert_eq!(rows(&["abc".into(), String::new(), "d".into()], 3), "abc\r\n\x1b[K\r\nd");
    }

    #[test]
    fn a_stored_run_says_what_it_found() {
        let run = serde_json::json!({"best": {"label": "A", "tied_with": null}, "resolvers": 3});
        assert_eq!(verdict(&run), "A was fastest of 3");
        let run = serde_json::json!({"best": {"label": "A", "tied_with": "B"}, "resolvers": 3});
        assert_eq!(verdict(&run), "A tied with B for fastest");
        assert_eq!(verdict(&serde_json::json!({"best": null, "resolvers": 3})), "No resolver to recommend");
    }
}
