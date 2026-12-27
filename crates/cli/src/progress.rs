//! What `recursa run` says on stderr while it measures: one line redrawn in place where someone is watching a terminal,
//! and a plain line per finished phase everywhere else.

use recursa_engine::bench::{self, Mode, RunConfig, RunHandle, RunState, TestKind};
use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

/// How often to redraw the line.
pub const TICK: Duration = Duration::from_millis(100);
/// How often a phase still running says so where the line can't be redrawn.
const PLAIN_EVERY: Duration = Duration::from_secs(30);
pub const WIDTH: usize = 79;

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

/// How long each phase of this run should take, in run order and ms. Mirrors `runEstimateMs` in the UI.
fn estimates(c: &RunConfig, resolvers: usize, targets: usize) -> Vec<(&'static str, f64)> {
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

#[derive(PartialEq)]
enum Show {
    /// One line, redrawn.
    Live,
    /// A line at a time.
    Plain,
    Nothing,
}

pub struct Progress {
    show: Show,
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
}

impl Progress {
    /// `quiet` is output meant for a program: it gets progress only where someone is watching.
    pub fn new(quiet: bool) -> Self {
        let stderr = std::io::stderr();
        let watched = stderr.is_terminal();
        let show = if watched && escapes(&stderr) {
            Show::Live
        } else if watched || !quiet {
            Show::Plain
        } else {
            Show::Nothing
        };
        Progress { show, out: String::new(), plan: vec![], read: 0, now: None, said: Instant::now(), stopping: false }
    }

    /// Redraw the line. Line wrap is off while it draws, so a narrow terminal cuts it short instead of filling up.
    fn draw(&mut self, text: &str) {
        if self.show == Show::Live {
            self.out += &format!("\r\x1b[?7l{text}\x1b[K\x1b[?7h");
        }
    }

    /// Print a line that stays.
    fn say(&mut self, text: &str) {
        self.draw("");
        if self.show != Show::Nothing {
            self.out += text;
            self.out.push('\n');
        }
    }

    fn flush(&mut self) {
        let mut e = std::io::stderr().lock();
        let _ = e.write_all(std::mem::take(&mut self.out).as_bytes()).and_then(|()| e.flush());
    }

    /// Before the run, and until it knows its targets: nothing to count yet.
    pub fn checking(&mut self) {
        self.draw("Checking your network");
        self.flush();
    }

    fn start(&mut self, s: &RunState) {
        let c = &s.config;
        self.plan = estimates(c, s.resolvers.len(), s.targets.len());
        let what = if c.mode == Mode::Extended {
            format!("{} lookups each", c.samples)
        } else {
            let names: Vec<&str> = c.tests.iter().filter_map(|t| phase(t.key())).map(|p| p.1).collect();
            format!("{}, {} queries each", names.join(", "), c.samples)
        };
        let total = self.plan.iter().map(|p| p.1).sum::<f64>();
        self.say(&format!("Testing {}: {what}.", scope(s)));
        self.say(&format!("This takes about {}. Ctrl-C stops it and shows the results so far.\n", span(total)));
    }

    /// Catch up with the run. The state is let go before anything is written: a terminal that is slow to take the
    /// text must not hold up a measurement.
    pub fn update(&mut self, h: &RunHandle) {
        self.read_state(&h.state());
        self.flush();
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
                self.say(&format!("  {name:<14}{:>10}  {}", span(*at as f64 - from), outcome(s, &was)));
            }
            self.now = known.then(|| (id.clone(), *at as f64));
            self.said = Instant::now();
        }
        let Some((id, from)) = &self.now else { return };
        let elapsed = (bench::now_ms() - s.started_at) as f64;
        let text = line(id, s.done, s.total, elapsed, left(&self.plan, id, elapsed - from, s.done, s.total));
        if self.show == Show::Plain && self.said.elapsed() >= PLAIN_EVERY {
            self.said = Instant::now();
            self.say(&text);
        }
        self.draw(&text);
    }

    /// Ctrl-C was pressed: say so whatever the output is for, since someone is there.
    pub fn stop(&mut self) {
        self.stopping = true;
        self.clear();
        eprintln!("\nStopping. Press Ctrl-C again to quit without the results.");
    }

    /// Clear the line for whatever is printed next.
    pub fn clear(&mut self) {
        self.draw("");
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn times_read_as_words() {
        assert_eq!([span(24_400.0), span(60_000.0), span(72_000.0), span(3_900_000.0)], ["24 s", "1 min", "1 min 12 s", "1 h 5 min"]);
    }
}
