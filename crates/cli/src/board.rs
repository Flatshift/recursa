//! The chart in `recursa run`: a row per resolver, with the spread of one test as a bar and the medians beside it.

use recursa_engine::bench::{self, RunState, TargetInfo, TestKind};

/// The narrowest terminal the chart fits.
pub const NARROW: usize = 80;
/// From this width the chart is finer and each number has its 95th percentile.
const WIDE: usize = 110;
/// Where the chart can end, in ms.
const AXES: [f64; 9] = [10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0];

pub const BOLD: &str = "1";
pub const DIM: &str = "2";
pub const ACCENT: &str = "36";
pub const GREEN: &str = "32";

/// Whether to use color and weight. Nothing is said by them alone.
#[derive(Clone, Copy)]
pub struct Paint(pub bool);

impl Paint {
    pub fn on(self, code: &str, text: &str) -> String {
        if self.0 { format!("\x1b[{code}m{text}\x1b[0m") } else { text.into() }
    }
}

pub fn test_name(k: TestKind) -> &'static str {
    match k {
        TestKind::Cached => "Cached",
        TestKind::Uncached => "Uncached",
        TestKind::Tld => "TLD",
    }
}

fn heading(k: TestKind) -> &'static str {
    if k == TestKind::Tld { "TLD" } else { k.key() }
}

/// How wide a test's column is, the space before it included.
fn column(k: TestKind, wide: bool) -> usize {
    match (k, wide) {
        (TestKind::Cached, false) => 9,
        (TestKind::Uncached, false) => 11,
        (TestKind::Tld, false) => 6,
        (TestKind::Uncached, true) => 12,
        (_, true) => 10,
    }
}

fn ms(v: f64) -> String {
    if v < 100.0 { format!("{v:.1}") } else { format!("{v:.0}") }
}

/// `text` cut to `n` characters.
fn cut(text: &str, n: usize) -> String {
    if text.chars().count() <= n { text.into() } else { text.chars().take(n.saturating_sub(1)).chain(['…']).collect() }
}

/// The bar: from the fastest answer to the 95th percentile, with the median marked.
fn bar(min: f64, p50: f64, p95: f64, axis: f64, cells: usize, paint: Paint) -> String {
    let last = cells - 1;
    let at = |v: f64| ((v / axis * last as f64).round() as usize).min(last);
    let cell = |x: usize| {
        if x == at(p50) && p50 <= axis {
            (ACCENT, '●')
        } else if x == last && p95 > axis {
            ("", '▸')
        } else if (at(min)..=at(p95)).contains(&x) {
            ("", '━')
        } else {
            (DIM, '·')
        }
    };
    let cells: Vec<(&str, char)> = (0..cells).map(cell).collect();
    let runs = cells.chunk_by(|a, b| a.0 == b.0).map(|run| (run[0].0, run.iter().map(|c| c.1).collect::<String>()));
    runs.map(|(code, text)| if code.is_empty() { text } else { paint.on(code, &text) }).collect()
}

/// The chart, a line at a time. `running` is the test under way; without one the bars show the Uncached test, or the
/// last test that has a result. `axis` is where the chart ends: it only grows, so bars stay comparable while a run goes
/// on. At most `most` lines are for resolvers. `None` is the summary's chart: every resolver, and bars alone, as its table
/// has the numbers. `caption` stands in until something has been measured.
pub fn chart(
    s: &RunState,
    running: Option<TestKind>,
    axis: &mut f64,
    cols: usize,
    most: Option<usize>,
    caption: &str,
    paint: Paint,
) -> Vec<String> {
    let wide = cols >= WIDE;
    let numbers = most.is_some();
    let (names, cells) = match (wide, numbers) {
        (true, true) => (27, 41),
        (false, true) => (23, 21),
        (true, false) => (27, 77),
        (false, false) => (23, 51),
    };
    let tests = &s.config.tests;
    let live = running.map(|k| bench::summaries(s, k)).unwrap_or_default();
    let got = |t: &TargetInfo, k: TestKind| {
        let v = if running == Some(k) { live[t.idx].as_ref() } else { t.stats.get(k.key()) };
        v.filter(|v| v.p50.is_finite()).cloned()
    };

    // Room for half as much again as the medians, all but the slowest quarter: one far resolver shouldn't squeeze the
    // rest together. A test under way counts once half its answers are in, as a median of a few is no guide.
    for k in tests {
        let enough = |n: u32| running != Some(*k) || n as usize * 2 >= s.config.samples as usize;
        let mut medians: Vec<f64> = s.targets.iter().filter_map(|t| got(t, *k)).filter(|v| enough(v.ok)).map(|v| v.p50).collect();
        medians.sort_by(f64::total_cmp);
        if let Some(m) = medians.get((medians.len().saturating_sub(1) as f64 * 0.75).round() as usize) {
            *axis = axis.max(AXES.into_iter().find(|a| *a >= m * 1.5).unwrap_or(AXES[8]));
        }
    }
    let end = if *axis > 0.0 { *axis } else { 100.0 };

    let charted = running.or_else(|| {
        let has = |k: &TestKind| s.targets.iter().any(|t| got(t, *k).is_some());
        let k = TestKind::Uncached;
        if tests.contains(&k) && has(&k) { Some(k) } else { tests.iter().rev().copied().find(has) }
    });
    let caption = match charted {
        None => caption.to_string(),
        Some(k) => {
            let counts = s.targets.iter().filter(|t| t.state == "ready").map(|t| got(t, k).map_or(0, |v| v.ok));
            let (lo, hi) = counts.fold((u32::MAX, 0), |(lo, hi), n| (lo.min(n), hi.max(n)));
            let answers = if lo >= hi { hi.to_string() } else { format!("{lo} to {hi}") };
            if running.is_some() {
                format!("{} so far, {answers} of {} answers", test_name(k), s.config.samples)
            } else {
                format!("{}, {answers} answers each", test_name(k))
            }
        }
    };
    let unit = match charted {
        Some(_) if !numbers => "",
        None => "",
        Some(_) if wide => "   numbers are median/p95 in ms",
        Some(_) => "   numbers are medians in ms",
    };
    let mut out = vec![format!("  {}{}", paint.on(BOLD, &caption), paint.on(DIM, unit))];

    let scale = format!("{:<half$}{:<rest$}{end}", 0, end / 2.0, half = cells / 2, rest = cells - cells / 2 - end.to_string().len());
    let mut head = paint.on(DIM, &format!("  {:names$} {scale}{}", "", if numbers { " score" } else { "" }));
    let columns = if numbers { &tests[..] } else { &[] };
    for k in columns {
        let w = column(*k, wide);
        head += &if charted == Some(*k) {
            paint.on(ACCENT, &format!("{:>w$}", format!("● {}", heading(*k))))
        } else {
            paint.on(DIM, &format!("{:>w$}", heading(*k)))
        };
    }
    out.push(head);

    let several = crate::several(s);
    let mut rows = bench::ranked(s);
    // Until each test has a result, a score is only of the tests so far and can put the wrong resolver first.
    let scored = !numbers || tests.iter().all(|k| s.targets.iter().any(|t| t.stats.contains_key(k.key())));
    if !scored {
        rows.sort_by_key(|r| r.target.idx);
    }
    let shown = most.filter(|most| rows.len() > *most).map_or(rows.len(), |most| most.saturating_sub(1));
    for r in &rows[..shown] {
        let t = r.target;
        let via = if several { format!(" {}", crate::via(t.transport, t.family)) } else { String::new() };
        let name = cut(&crate::label(t), names - via.chars().count()) + &via;
        let mut row = format!("{}{name:<names$} ", if bench::is_system(s, t) { "* " } else { "  " });
        if !matches!(t.state.as_str(), "ready" | "pending") {
            let room = cells + if numbers { 6 + tests.iter().map(|k| column(*k, wide)).sum::<usize>() } else { 0 };
            row += &paint.on(DIM, &cut(t.reason.as_deref().unwrap_or(&t.state), room));
            out.push(row);
            continue;
        }
        row += &match charted.and_then(|k| got(t, k)) {
            Some(v) => bar(v.min, v.p50, v.p95, end, cells, paint),
            None => paint.on(DIM, &"·".repeat(cells)),
        };
        if numbers {
            row += &match r.composite.filter(|_| scored) {
                Some(c) => paint.on(BOLD, &format!("{:>6}", ms(c))),
                None => paint.on(DIM, &format!("{:>6}", "·")),
            };
        }
        for k in columns {
            let w = column(*k, wide);
            row += &match got(t, *k) {
                None => paint.on(DIM, &format!("{:>w$}", "·")),
                Some(v) => {
                    let n = if wide { format!("{}/{:.*}", ms(v.p50), usize::from(v.p95 < 10.0), v.p95) } else { ms(v.p50) };
                    let n = format!("{n:>w$}");
                    if charted == Some(*k) { paint.on(ACCENT, &n) } else { n }
                }
            };
        }
        out.push(row);
    }
    if shown < rows.len() {
        out.push(paint.on(DIM, &format!("  and {} more", rows.len() - shown)));
    }
    let you = if s.targets.iter().any(|t| bench::is_system(s, t)) { "   * the resolver you use now" } else { "" };
    out.push(paint.on(DIM, &format!("  ━ fastest to p95   ● median   ▸ past {end} ms{you}")));
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use recursa_engine::bench::{Outcome, RunConfig, Sample};
    use recursa_engine::net::Transport;

    /// A run of these resolvers in which each query of a test took the target's next time, in ms, and `None` failed.
    /// The Cached test is over and the Uncached one under way.
    pub fn run(targets: &[(&str, &[Option<u32>])]) -> RunState {
        let target = |(idx, (name, _)): (usize, &(&str, &[Option<u32>]))| TargetInfo {
            idx,
            resolver_id: format!("r{idx}"),
            provider: name.to_string(),
            variant: String::new(),
            transport: Transport::Udp,
            family: "v4",
            ip: "192.0.2.1".into(),
            endpoint: String::new(),
            bootstrap: None,
            state: "ready".into(),
            reason: None,
            setup_ms: None,
            tls: None,
            stats: Default::default(),
            intercepted: false,
            hops: None,
            cache_hits: None,
        };
        let sample = |t: usize, k, i: usize, ms: Option<u32>| Sample {
            t: t as u16,
            k,
            i: i as u32,
            us: ms.unwrap_or(0) * 1000,
            o: if ms.is_some() { Outcome::Ok } else { Outcome::Timeout },
            // Apart from every other target's, so no failure is taken for the network's.
            at: (t * 100_000 + i * 1000) as u32,
            h: 0,
            d: None,
            x: false,
        };
        let mut s = RunState {
            id: "t".into(),
            started_at: 0,
            finished_at: None,
            status: "running".into(),
            phase: "uncached".into(),
            done: 0,
            total: 0,
            config: RunConfig { samples: 4, ..RunConfig::with_resolvers(vec![]) },
            env: Default::default(),
            resolvers: vec![],
            targets: targets.iter().enumerate().map(target).collect(),
            samples: [TestKind::Cached, TestKind::Uncached]
                .iter()
                .flat_map(|k| {
                    targets.iter().enumerate().flat_map(move |(t, x)| x.1.iter().enumerate().map(move |(i, ms)| sample(t, *k, i, *ms)))
                })
                .collect(),
            warm: vec![],
            probes: Default::default(),
            intel: Default::default(),
            live: Default::default(),
            notes: vec![],
            zones: vec![],
            cdn: None,
            cdn_lookups: Default::default(),
            cdn_timing: None,
            cdn_naming: None,
            link: None,
            paths: Default::default(),
            routes: Default::default(),
            rates: Default::default(),
            timings: vec![],
            extended: None,
            forwarders_checked: false,
            seq: 0,
        };
        for (t, v) in bench::summaries(&s, TestKind::Cached).into_iter().enumerate() {
            s.targets[t].stats.extend(v.map(|v| ("cached".to_string(), v)));
        }
        s
    }

    fn drawn(s: &RunState, cols: usize, most: usize) -> Vec<String> {
        chart(s, Some(TestKind::Uncached), &mut 0.0, cols, Some(most), "", Paint(false))
    }

    #[test]
    fn a_row_has_the_spread_and_the_numbers() {
        let s = run(&[("Far", &[Some(50); 4]), ("Near", &[Some(10), Some(20), Some(20), Some(30)])]);
        assert_eq!(
            drawn(&s, 80, 9),
            [
                "  Uncached so far, 4 of 4 answers   numbers are medians in ms",
                "                          0         50      100 score   cached ● uncached   TLD",
                "  Far                     ··········●··········     ·     50.0       50.0     ·",
                "  Near                    ··━━●━━··············     ·     20.0       20.0     ·",
                "  ━ fastest to p95   ● median   ▸ past 100 ms",
            ]
        );
        let wide = drawn(&s, 110, 9);
        assert!(wide[3].contains("20.0/"), "{wide:?}");
        for (lines, cols) in [(drawn(&s, 80, 9), 80), (wide, 110)] {
            assert!(lines.iter().all(|l| l.chars().count() < cols), "{lines:?}");
        }
    }

    #[test]
    fn scores_wait_for_every_test_and_the_summary_leaves_them_to_its_table() {
        let mut s = run(&[("Far", &[Some(50); 4]), ("Near", &[Some(10), Some(20), Some(20), Some(30)])]);
        for t in &mut s.targets {
            let cached = t.stats["cached"].clone();
            t.stats.extend([("uncached".into(), cached.clone()), ("tld".into(), cached)]);
        }
        let live = chart(&s, None, &mut 0.0, 80, Some(9), "", Paint(false));
        assert_eq!(live[2], "  Near                    ··━━●━━··············  20.0     20.0       20.0  20.0");
        assert_eq!(
            chart(&s, None, &mut 0.0, 80, None, "", Paint(false)),
            [
                "  Uncached, 4 answers each",
                "                          0                        50                     100",
                "  Near                    ·····━━━━━●━━━━····································",
                "  Far                     ·························●·························",
                "  ━ fastest to p95   ● median   ▸ past 100 ms",
            ]
        );
    }

    #[test]
    fn slow_silent_and_unmeasured_resolvers_stay_in_the_chart() {
        let mut s = run(&[
            ("Near", &[Some(10); 4]),
            ("Slow", &[Some(900); 4]),
            ("Silent", &[None; 4]),
            ("Refused", &[]),
            ("B", &[Some(12); 4]),
            ("C", &[Some(14); 4]),
        ]);
        (s.targets[3].state, s.targets[3].reason) = ("failed".into(), Some("it closed the connection ".repeat(9)));
        let lines = drawn(&s, 80, 9);
        let row = |name: &str| lines.iter().find(|l| l.contains(name)).unwrap_or_else(|| panic!("{name} in {lines:?}"));
        assert!(row("Slow").contains("·▸"), "{lines:?}");
        assert!(!row("Silent").contains(['●', '━']), "{lines:?}");
        assert!(row("Refused").contains("it closed the connection"), "{lines:?}");
        assert!(lines.iter().all(|l| l.chars().count() < 80), "{lines:?}");
    }

    #[test]
    fn a_short_terminal_says_how_many_rows_it_leaves_out() {
        let s = run(&[("A", &[Some(10); 4]), ("B", &[Some(20); 4]), ("C", &[Some(30); 4]), ("D", &[Some(40); 4])]);
        assert_eq!(drawn(&s, 80, 4).len(), 7);
        let lines = drawn(&s, 80, 3);
        assert_eq!((lines.len(), lines[4].as_str()), (6, "  and 2 more"));
    }

    #[test]
    fn the_axis_never_shrinks_and_color_adds_only_codes() {
        let s = run(&[("A", &[Some(10); 4])]);
        let mut axis = 200.0;
        let plain = chart(&s, Some(TestKind::Uncached), &mut axis, 80, Some(9), "", Paint(false));
        assert_eq!(axis, 200.0);
        let color = chart(&s, Some(TestKind::Uncached), &mut axis, 80, Some(9), "", Paint(true)).join("\n");
        let bare = [ACCENT, BOLD, DIM, "0"].iter().fold(color, |s, code| s.replace(&format!("\x1b[{code}m"), ""));
        assert_eq!(bare, plain.join("\n"));
    }
}
