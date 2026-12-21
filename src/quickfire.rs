//! Quick-fire answers: a page that asks one question after another (a quiz,
//! a "spot the bug" round, a sorting task), answered at local speed.
//!
//! The model sets the question once. The loop then reads the options from
//! Accessibility (a few milliseconds), asks the fast decision model which
//! one answers it (about 70 ms), clicks it, and waits for the options to
//! change. No screenshots and no turns of the main model in between, as in
//! [`crate::reflex`] for colours.
//!
//! What it clicks stays inside the group of options it started on, and it
//! never presses a control that sends, submits or buys.

use crate::ax::{Element, Node, PageReader};
use crate::config::DeciderConfig;
use crate::control::{Controller, Interrupted};
use crate::decider;
use crate::shared::{Shared, Status};
use anyhow::{anyhow, Result};
use enigo::Button;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub const MAX_SECONDS: f64 = 300.0;
/// How long the page may take to become readable.
const PAGE_WAIT: Duration = Duration::from_secs(4);
/// How long the first question may take to show up (a countdown, a load).
const FIRST_WAIT: Duration = Duration::from_secs(12);
/// No options for this long after an answer: the round is over.
const GONE_FOR: Duration = Duration::from_millis(2500);
/// The same options still there this long after a click: it didn't take.
const STUCK_FOR: Duration = Duration::from_millis(3000);
/// The same options under different text count as a new question once the
/// text has held still this long ("Correct!" shows for less).
const SAME_OPTIONS_SETTLE: Duration = Duration::from_millis(700);
/// How long options that came up while waiting are left alone after "none of
/// these answers it". Still there after that, they are the question.
const DOUBT_FOR: Duration = Duration::from_millis(1000);
/// The most options one question can have.
const MAX_OPTIONS: usize = 40;
/// How much of the page's other text goes along with the question.
const PAGE_TEXT: usize = 600;

#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    /// What to pick each time ("the line of code with the bug").
    pub question: String,
    /// A control to click first, once the loop is ready ("Start").
    pub start: Option<String>,
    pub seconds: f64,
    pub max_answers: Option<u32>,
}

impl Spec {
    pub fn describe(&self) -> String {
        format!("Quick-fire: {}", crate::tools::ellipsize(&self.question, 60))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub role: String,
    pub text: String,
    pub frame: (f64, f64, f64, f64),
}

/// Things to click that sit side by side in the page.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// The roles from the page down to the options. The next question's
    /// options are the group with the same one.
    pub path: String,
    pub options: Vec<Choice>,
}

impl Group {
    fn texts(&self) -> Vec<&str> {
        self.options.iter().map(|o| o.text.as_str()).collect()
    }

    /// Buttons that send, submit or buy: never answers to a question. A
    /// line of code or text may well say "send", so only real controls count.
    fn risky(&self) -> bool {
        self.options.iter().any(|o| crate::ax::pressable(&o.role) && crate::guard::risky_click(&o.text))
    }
}

/// A page's groups of options and the rest of its text.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Page {
    pub groups: Vec<Group>,
    pub text: String,
}

fn texts(n: &Node, out: &mut Vec<String>) {
    if n.kids.is_empty() || (n.press && !n.text.trim().is_empty() && n.role != "AXGroup") {
        if !n.text.trim().is_empty() {
            out.push(n.text.trim_end().to_string());
        }
        return;
    }
    for k in &n.kids {
        texts(k, out);
    }
}

/// How many things to click are inside `n`, itself not counted.
fn clickable_inside(n: &Node) -> usize {
    n.kids.iter().map(|k| usize::from(k.press) + clickable_inside(k)).sum()
}

/// Whether `n` is one thing to click. A web app often listens for clicks on
/// the box around the whole page, which makes that box clickable too: one
/// that holds several things to click is their container, not an option.
fn clickable(n: &Node) -> bool {
    n.press && (n.role != "AXGroup" || clickable_inside(n) < 2)
}

/// Whether `a` covers all of `b`.
fn covers(a: &Node, b: &Node) -> bool {
    let ((ax, ay, aw, ah), (bx, by, bw, bh)) = (a.frame, b.frame);
    ax <= bx && ay <= by && ax + aw >= bx + bw && ay + ah >= by + bh
}

/// The one thing to click in `n`: itself, or the only one inside it.
fn target(n: &Node) -> Option<&Node> {
    if clickable(n) {
        return Some(n);
    }
    let mut found = n.kids.iter().filter_map(target);
    let one = found.next()?;
    found.next().is_none().then_some(one)
}

/// Every group of two or more options on the page, and all its other text
/// in reading order.
pub fn page(root: &Node) -> Page {
    let mut p = Page::default();
    let mut loose = Vec::new();
    walk(root, String::new(), &mut p.groups, &mut loose);
    p.text = loose.join("\n").chars().take(PAGE_TEXT).collect();
    p
}

fn walk(n: &Node, path: String, groups: &mut Vec<Group>, loose: &mut Vec<String>) {
    let path = format!("{path}/{}", n.role);
    let mut pieces: Vec<(&Node, Vec<String>)> = Vec::new();
    for t in n.kids.iter().filter_map(target) {
        let mut words = Vec::new();
        texts(t, &mut words);
        if !words.is_empty() && t.frame.2 > 1.0 && t.frame.3 > 1.0 {
            pieces.push((t, words));
        }
    }
    let same_role = pieces.windows(2).all(|w| w[0].0.role == w[1].0.role);
    // Options lie side by side. A page with a button floating over it doesn't.
    let apart = pieces.len() > MAX_OPTIONS
        || !pieces.iter().enumerate().any(|(i, a)| pieces.iter().enumerate().any(|(j, b)| i != j && covers(a.0, b.0)));
    if pieces.len() >= 2 && pieces.len() <= MAX_OPTIONS && same_role && apart {
        // "1", "2", "3"… in front of each is numbering, not text.
        let numbered = pieces.iter().enumerate().all(|(i, (_, w))| w[0].trim().parse() == Ok(i + 1));
        let options = pieces
            .iter()
            .map(|(t, w)| Choice {
                role: t.role.clone(),
                text: w[usize::from(numbered)..].join(" "),
                frame: t.frame,
            })
            .collect();
        groups.push(Group { path: format!("{path}/{}", pieces[0].0.role), options });
        // What's beside the options is still page text.
        for k in n.kids.iter().filter(|k| target(k).is_none()) {
            texts(k, loose);
        }
        return;
    }
    if n.kids.is_empty() || clickable(n) {
        texts(n, loose);
    } else {
        for k in &n.kids {
            walk(k, path.clone(), groups, loose);
        }
    }
}

/// The control named `name` in the page itself: the browser's own buttons
/// are not looked at.
fn start_button(root: &Node, name: &str) -> Result<Element> {
    fn collect(n: &Node, out: &mut Vec<Element>) {
        if n.press || n.role == "AXStaticText" {
            let mut words = Vec::new();
            texts(n, &mut words);
            // A clickable box is a button in all but name.
            let role = if n.role == "AXGroup" { "AXButton" } else { &n.role };
            out.push(Element { role: role.into(), label: words.join(" "), frame: n.frame });
        }
        n.kids.iter().for_each(|k| collect(k, out));
    }
    let mut all = Vec::new();
    collect(root, &mut all);
    let (_, mut named) = crate::ax::best_named(name, &all);
    match named.len() {
        0 => {
            let seen: Vec<String> = all.iter().take(8).map(|e| crate::tools::ellipsize(&e.label, 30)).collect();
            Err(anyhow!("no {name:?} to start with in the front window, which shows: {}", seen.join(" | ")))
        }
        1 if crate::guard::risky_click(&named[0].label) => {
            Err(anyhow!("{:?} sends or submits something; quickfire doesn't press it", named[0].label))
        }
        1 => Ok(named.remove(0)),
        n => Err(anyhow!("{n} things on the page are called {name:?}; click the right one yourself, then call quickfire without 'start'")),
    }
}

/// Text without its digits: a clock or a "3 of 20" is not a new question.
fn wording(text: &str) -> String {
    text.chars().filter(|c| !c.is_ascii_digit()).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Time,
    MaxAnswers,
    /// The options went away: the round is over.
    Finished,
    NeverStarted,
    Stuck,
    NoAnswer,
    Stopped,
    TakenOver,
}

#[derive(Debug, Clone)]
pub struct Report {
    /// Per answer: what was clicked, how sure, and options seen → clicked, ms.
    pub answers: Vec<(String, f64, f64)>,
    /// How many of them the backup model gave.
    pub backup: u32,
    /// Page reads, ms, summed, and how many.
    pub read_ms: f64,
    pub reads: u32,
    /// First question seen → last click.
    pub elapsed: Duration,
    pub stop: StopReason,
}

impl Report {
    pub fn summary(&self) -> String {
        let why = match self.stop {
            StopReason::Time => "time limit reached",
            StopReason::MaxAnswers => "max_answers reached",
            StopReason::Finished => "no more questions on screen",
            StopReason::NeverStarted => "no question with clickable options appeared",
            StopReason::Stuck => "a click changed nothing",
            StopReason::NoAnswer => "the decision model gave no answer",
            StopReason::Stopped => "stopped by the user",
            StopReason::TakenOver => "the user took control of the mouse",
        };
        let ms: Vec<f64> = self.answers.iter().map(|a| a.2).collect();
        let mean = crate::reflex::mean(&ms).map(|m| format!("{m:.0} ms each from seeing it to clicking")).unwrap_or_default();
        let unsure: Vec<String> = self
            .answers
            .iter()
            .enumerate()
            .filter(|(_, a)| a.1 < 0.5)
            .map(|(i, a)| format!("#{} {:?}", i + 1, crate::tools::ellipsize(a.0.trim(), 40)))
            .collect();
        let unsure = if unsure.is_empty() { String::new() } else { format!(" Unsure of {}.", unsure.join(", ")) };
        let backup = if self.backup > 0 { format!(" The backup model gave {} of them.", self.backup) } else { String::new() };
        format!(
            "quickfire finished ({why}): {} answered in {:.1}s, {mean}; {:.0} ms a page read.{backup}{unsure} \
             Look at the screen for the result.",
            self.answers.len(),
            self.elapsed.as_secs_f64(),
            if self.reads > 0 { self.read_ms / self.reads as f64 } else { 0.0 },
        )
    }
}

/// Answer questions until they run out, the time is up, or the user stops
/// or takes over.
pub fn run(ctl: &mut Controller, shared: &Shared, cfg: &DeciderConfig, spec: &Spec) -> Result<Report> {
    if !crate::ax::trusted() {
        return Err(anyhow!("quickfire needs the Accessibility permission to read the options"));
    }
    // A browser builds a page's tree only once asked, and takes a moment.
    let ready = Instant::now() + PAGE_WAIT;
    let (reader, start) = loop {
        let opened = PageReader::open().ok_or_else(|| anyhow!("can't read the front window")).and_then(|reader| {
            let Some(name) = &spec.start else { return Ok((reader, None)) };
            let root = reader.read().ok_or_else(|| anyhow!("can't read the page"))?;
            let e = start_button(&root, name)?;
            Ok((reader, Some((page(&root), e))))
        });
        match opened {
            Err(_) if Instant::now() < ready && !shared.stop_requested() => std::thread::sleep(Duration::from_millis(50)),
            other => break other?,
        }
    };
    let mut r = Report { answers: Vec::new(), backup: 0, read_ms: 0.0, reads: 0, elapsed: Duration::ZERO, stop: StopReason::Time };
    let read = |r: &mut Report| {
        let t = Instant::now();
        let p = reader.read().map(|n| page(&n)).unwrap_or_default();
        r.read_ms += t.elapsed().as_secs_f64() * 1000.0;
        r.reads += 1;
        p
    };

    // Groups already on the page (its menu, its Start button's
    // neighbours) are not the first question when a start is given.
    let mut passed: Vec<Vec<String>> = Vec::new();
    if let Some((before, e)) = start {
        passed = before.groups.iter().map(|g| g.texts().iter().map(|t| t.to_string()).collect()).collect();
        let (x, y) = e.center();
        log::info!("quickfire: starting with {}", e.describe());
        ctl.click_at(x.round() as i32, y.round() as i32, Button::Left, 1)?;
    }

    // What was there before the first question, and options that came up
    // since but don't look like answers, with when that was said.
    let mut before: Option<Page> = None;
    let mut doubted: Vec<(Vec<String>, Instant)> = Vec::new();

    let begun = Instant::now();
    let deadline = begun + Duration::from_secs_f64(spec.seconds.clamp(1.0, MAX_SECONDS));
    let mut path: Option<String> = None;
    // The last answered question, when it was clicked, and what the text
    // around it says now and since when.
    let mut last: Option<(Vec<String>, String, Instant)> = None;
    let mut around: (String, Instant) = (String::new(), begun);
    let mut last_seen = begun;
    let mut first_seen: Option<Instant> = None;
    let mut last_click = begun;

    r.stop = loop {
        if shared.stop_requested() {
            break StopReason::Stopped;
        }
        if shared.takeover.load(Ordering::SeqCst) {
            break StopReason::TakenOver;
        }
        let now = Instant::now();
        if now >= deadline {
            break StopReason::Time;
        }
        if spec.max_answers.is_some_and(|m| r.answers.len() as u32 >= m) {
            break StopReason::MaxAnswers;
        }

        let p = read(&mut r);
        let seen = Instant::now();
        let words = wording(&p.text);
        if words != around.0 {
            around = (words.clone(), seen);
        }
        let before = before.get_or_insert_with(|| p.clone());
        let doubt = |t: &[&str]| doubted.iter().find(|(x, _)| x == t).map(|(_, at)| *at);
        let group = p.groups.iter().find(|g| {
            let t = g.texts();
            let new = || !passed.iter().any(|x| *x == t) && doubt(&t).is_none_or(|at| seen.duration_since(at) >= DOUBT_FOR);
            !g.risky() && path.as_ref().map_or_else(new, |want| *want == g.path)
        });
        let Some(group) = group else {
            let waited = seen.duration_since(last_seen);
            if path.is_some() && waited >= GONE_FOR {
                break StopReason::Finished;
            }
            if path.is_none() && waited >= FIRST_WAIT {
                break StopReason::NeverStarted;
            }
            std::thread::sleep(Duration::from_millis(4));
            continue;
        };
        if path.is_some() {
            last_seen = seen;
        }
        let options = group.texts();

        if let Some((old, old_words, clicked)) = &last {
            let same = *old == options;
            let new_text = words != *old_words && seen.duration_since(around.1) >= SAME_OPTIONS_SETTLE;
            if same && !new_text {
                if seen.duration_since(*clicked) >= STUCK_FOR {
                    break StopReason::Stuck;
                }
                std::thread::sleep(Duration::from_millis(4));
                continue;
            }
        }

        let may_be_none = path.is_none() && doubt(&options).is_none();
        // Ask, and keep reading meanwhile: a page still settling (or read
        // halfway through a change) must not be clicked on this answer.
        let (answer, steady) = std::thread::scope(|s| {
            let ask = s.spawn(|| decider::choice_or_backup(cfg, &spec.question, &p.text, &options, may_be_none));
            let steady = loop {
                let again = read(&mut r);
                let steady = again.groups.iter().any(|g| g == group);
                if !steady || ask.is_finished() {
                    break steady;
                }
            };
            (ask.join().ok().flatten(), steady)
        });
        if !steady {
            log::debug!("quickfire: the page changed while asking, after {:.0} ms", seen.elapsed().as_secs_f64() * 1000.0);
            continue;
        }
        let (pick, sure) = match answer {
            Some((Some(i), sure, backup)) => {
                r.backup += u32::from(backup);
                (i, sure)
            }
            Some((None, ..)) => {
                // Something else on the page; the question is still to come.
                // Or it is the question, and a trick one: options that came up
                // while waiting get asked about again if they stay.
                let these = options.iter().map(|t| t.to_string()).collect();
                if before.groups.iter().any(|g| g.texts() == options) {
                    passed.push(these);
                } else {
                    doubted.push((these, Instant::now()));
                }
                continue;
            }
            None => break StopReason::NoAnswer,
        };

        let (x, y, w, h) = group.options[pick].frame;
        let clicked = ctl.click_at((x + w / 2.0).round() as i32, (y + h / 2.0).round() as i32, Button::Left, 1);
        if let Err(e) = &clicked
            && e.downcast_ref::<Interrupted>().is_some()
        {
            break if shared.takeover.load(Ordering::SeqCst) { StopReason::TakenOver } else { StopReason::Stopped };
        }
        clicked?;
        let done = Instant::now();
        let ms = done.duration_since(seen).as_secs_f64() * 1000.0;
        let gap = last.as_ref().map(|(_, _, at)| seen.duration_since(*at).as_secs_f64() * 1000.0).unwrap_or_default();
        log::info!("quickfire: {:?} ({sure:.2}) in {ms:.0} ms, {gap:.0} ms after the last click", options[pick]);
        r.answers.push((options[pick].to_string(), sure, ms));
        first_seen.get_or_insert(seen);
        last_click = done;
        last_seen = done;
        path.get_or_insert_with(|| group.path.clone());
        last = Some((options.iter().map(|t| t.to_string()).collect(), words, done));
        shared.set_status(Status::Acting(format!("Quick-fire: {} answered", r.answers.len())));
    };
    r.elapsed = first_seen.map(|f| last_click.duration_since(f)).unwrap_or_default();
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> Node {
        Node { role: "AXStaticText".into(), text: t.into(), frame: (12.0, 22.0, 50.0, 10.0), ..Node::default() }
    }

    fn down(n: &mut Node, by: f64) {
        n.frame.1 += by;
        n.kids.iter_mut().for_each(|k| down(k, by));
    }

    /// A box with its kids in rows, one below the other.
    fn boxed(role: &str, press: bool, mut kids: Vec<Node>) -> Node {
        kids.iter_mut().enumerate().for_each(|(i, k)| down(k, 40.0 * i as f64));
        Node { role: role.into(), press, frame: (10.0, 20.0, 300.0, 30.0), kids, ..Node::default() }
    }

    fn button(label: &str) -> Node {
        Node { text: label.into(), ..boxed("AXButton", true, vec![text(label)]) }
    }

    fn quiz(lines: &[&str]) -> Node {
        let rows = lines
            .iter()
            .enumerate()
            .map(|(i, l)| boxed("AXGroup", true, vec![text(&(i + 1).to_string()), boxed("AXGroup", false, vec![text(l)])]))
            .collect();
        boxed("AXWebArea", false, vec![text("Snippet 3 of 20"), boxed("AXGroup", false, rows), text("Correct")])
    }

    #[test]
    fn code_lines_are_one_group_without_their_numbers() {
        let p = page(&quiz(&["def f(n):", "    return n"]));
        assert_eq!(p.groups.len(), 1);
        assert_eq!(p.groups[0].texts(), ["def f(n):", "    return n"], "the indentation stays");
        assert_eq!(p.text, "Snippet 3 of 20\nCorrect");
    }

    #[test]
    fn the_next_question_has_the_same_path() {
        let a = page(&quiz(&["a = 1", "b = 2"]));
        let b = page(&quiz(&["x", "y", "z", "w"]));
        assert_eq!(a.groups[0].path, b.groups[0].path);
        let end = boxed("AXWebArea", false, vec![boxed("AXGroup", false, vec![button("Submit score"), button("Play again")])]);
        assert_ne!(a.groups[0].path, page(&end).groups[0].path, "the end screen's buttons are another group");
    }

    #[test]
    fn options_wrapped_in_list_items_count() {
        let li = |t: &str| boxed("AXGroup", false, vec![button(t)]);
        let p = page(&boxed("AXWebArea", false, vec![text("Capital of France?"), boxed("AXList", false, vec![li("Lyon"), li("Paris")])]));
        assert_eq!(p.groups[0].texts(), ["Lyon", "Paris"]);
        assert_eq!(p.text, "Capital of France?");
    }

    /// Qodo's Bug Chase: the app's root box is clickable, and so is the
    /// cookie button that floats over it.
    #[test]
    fn a_clickable_box_around_the_page_is_not_an_option() {
        let at = |n: Node, frame| Node { frame, ..n };
        let app = |kids| at(boxed("AXGroup", true, kids), (0.0, 0.0, 1300.0, 760.0));
        let cookies = || at(boxed("AXGroup", true, vec![text("COOKIE SETTINGS")]), (1250.0, 660.0, 40.0, 40.0));
        let line = |i: usize, t: &str| {
            let kids = vec![text(&i.to_string()), boxed("AXGroup", false, vec![text(t)])];
            at(boxed("AXGroup", true, kids), (16.0, 20.0 + 46.0 * i as f64, 1268.0, 46.0))
        };
        let code = boxed("AXGroup", false, vec![line(1, "s = ' hello '"), line(2, "print(s.strip())")]);
        let p = page(&boxed("AXWebArea", false, vec![app(vec![text("90s"), text("strip_bug.py"), code]), cookies()]));
        assert_eq!(p.groups.len(), 1);
        assert_eq!(p.groups[0].texts(), ["s = ' hello '", "print(s.strip())"]);
        assert!(p.text.starts_with("90s\nstrip_bug.py"), "{}", p.text);
        // The countdown before it offers nothing to choose from.
        assert!(page(&boxed("AXWebArea", false, vec![app(vec![text("3")]), cookies()])).groups.is_empty());
    }

    #[test]
    fn a_lone_button_is_no_group() {
        assert!(page(&boxed("AXWebArea", false, vec![text("Ready?"), button("Start")])).groups.is_empty());
    }

    #[test]
    fn the_start_button_is_the_one_so_named_and_never_a_submit() {
        let root = boxed("AXWebArea", false, vec![text("Start when you are ready"), button("Leaderboard"), button("Start")]);
        assert_eq!(start_button(&root, "Start").unwrap().label, "Start");
        assert!(start_button(&root, "Play").is_err());
        let send = boxed("AXWebArea", false, vec![button("Submit score")]);
        assert!(start_button(&send, "Submit score").is_err());
    }

    #[test]
    fn submit_buttons_are_never_answers_but_code_may_say_send() {
        let buttons = page(&boxed("AXWebArea", false, vec![button("Submit score"), button("Play again")]));
        assert!(buttons.groups[0].risky());
        assert!(!page(&quiz(&["socket.send(data)", "return data"])).groups[0].risky());
    }

    #[test]
    fn a_clock_is_not_a_new_question() {
        assert_eq!(wording("59 s left"), wording("8 s left"));
        assert_ne!(wording("Capital of France?"), wording("Capital of Peru?"));
    }

    #[test]
    fn the_report_names_what_it_was_unsure_of() {
        let r = Report {
            answers: vec![("return a".into(), 0.9, 90.0), ("  b = 2".into(), 0.2, 110.0)],
            backup: 1,
            read_ms: 30.0,
            reads: 3,
            elapsed: Duration::from_millis(1500),
            stop: StopReason::Finished,
        };
        let s = r.summary();
        assert!(s.contains("2 answered in 1.5s, 100 ms each") && s.contains("Unsure of #2 \"b = 2\""), "{s}");
    }
}
