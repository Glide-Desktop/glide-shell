use std::sync::Arc;
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use crate::oneshot;
use crate::polkit_agent::{Event, Request};
use crate::polkit_helper::{Cancel, Outcome, Report};

pub const ATTEMPTS: u8 = 3;
pub const DONE_HOLD: Duration = Duration::from_millis(1600);
const MAX_PASSWORD: usize = 512;

pub use glide_topbar::polkit::{Control, Face, Hint, Motion, Stage, View};

pub type Ahead = (u64, std::sync::mpsc::Receiver<Zeroizing<String>>, Cancel);

pub enum Submission {
    Nothing,
    Sent,
    Spawn(u64, Zeroizing<String>, Cancel),
}

#[cfg(test)]
impl Submission {
    const fn is_none(&self) -> bool {
        matches!(self, Self::Nothing)
    }

    fn expect(self, message: &str) -> (u64, Zeroizing<String>, Cancel) {
        match self {
            Self::Spawn(attempt, secret, cancel) => (attempt, secret, cancel),
            Self::Nothing | Self::Sent => panic!("{message}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Type(char),
    Backspace,
    Clear,
    Submit,
    Escape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    Changed,
    Close,
    Face,
}

#[derive(Debug, Clone, Copy, Default)]
struct Panels {
    reveal: bool,
    details: bool,
    shield: bool,
}

pub struct Prompt {
    pub request: Request,
    pub app: Option<String>,
    pub icon: Option<String>,
    pub exe: Option<String>,
    pub display: Option<String>,
    stage: Stage,
    password: Zeroizing<String>,
    open: Panels,
    failures: u8,
    broken: bool,
    note: Option<String>,
    said: Option<String>,
    shaken: Option<Instant>,
    checking: Option<Instant>,
    done: Option<Instant>,
    attempt: u64,
    answer: Option<oneshot::Sender<bool>>,
    cancel: Option<Cancel>,
    pub face_mode: bool,
    face: Option<Face>,
    parked: Option<std::sync::mpsc::Sender<Zeroizing<String>>>,
}

impl std::fmt::Debug for Prompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prompt")
            .field("action", &self.request.action)
            .field("stage", &self.stage)
            .field("failures", &self.failures)
            .finish_non_exhaustive()
    }
}

const LOCKOUT_PHRASES: [&str; 5] =
    ["account is locked", "account locked", "locked due to", "account has been locked", "заблоковано"];

fn is_lockout(text: &str) -> bool {
    let lower = text.to_lowercase();
    glide_greeter::ui::lockout_left(text).is_some() || LOCKOUT_PHRASES.iter().any(|phrase| lower.contains(phrase))
}

fn messages(report: &Report) -> impl Iterator<Item = &str> {
    report.errors.iter().chain(&report.notes).map(|text| text.trim()).filter(|text| !text.is_empty())
}

fn locked_out(report: &Report) -> Option<String> {
    messages(report).find(|text| is_lockout(text)).map(str::to_string)
}

fn said(report: &Report) -> Option<String> {
    messages(report).next().map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
}

impl Prompt {
    #[must_use]
    pub fn new(request: Request, answer: oneshot::Sender<bool>) -> Self {
        Self {
            request,
            app: None,
            icon: None,
            exe: None,
            display: None,
            stage: Stage::Ask,
            password: Zeroizing::new(String::with_capacity(MAX_PASSWORD)),
            open: Panels::default(),
            failures: 0,
            broken: false,
            note: None,
            said: None,
            shaken: None,
            checking: None,
            done: None,
            attempt: 0,
            answer: Some(answer),
            cancel: None,
            face_mode: false,
            face: None,
            parked: None,
        }
    }

    pub fn begin_face(&mut self) -> Option<Ahead> {
        if !self.face_mode || !self.editable() {
            return None;
        }
        self.end_conversation();
        let (sender, receiver) = std::sync::mpsc::channel();
        self.attempt += 1;
        let cancel = Cancel::default();
        self.cancel = Some(cancel.clone());
        self.parked = Some(sender);
        self.face = Some(Face::Looking);
        Some((self.attempt, receiver, cancel))
    }

    fn end_conversation(&mut self) {
        self.parked = None;
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }

    #[must_use]
    pub const fn stage(&self) -> Stage {
        self.stage
    }

    const fn editable(&self) -> bool {
        matches!(self.stage, Stage::Ask | Stage::Wrong)
    }

    pub fn type_char(&mut self, ch: char) -> bool {
        if !self.editable() || ch.is_control() || self.password.len() + ch.len_utf8() > MAX_PASSWORD {
            return false;
        }
        self.password.push(ch);
        self.settle_typing();
        true
    }

    pub fn backspace(&mut self) -> bool {
        if !self.editable() || self.password.pop().is_none() {
            return false;
        }
        self.settle_typing();
        true
    }

    pub fn clear(&mut self) -> bool {
        if !self.editable() || self.password.is_empty() {
            return false;
        }
        self.password.clear();
        true
    }

    fn settle_typing(&mut self) {
        if self.stage == Stage::Wrong {
            self.stage = Stage::Ask;
        }
        self.broken = false;
    }

    pub fn submit(&mut self, now: Instant) -> Submission {
        if !self.editable() || self.password.is_empty() {
            return Submission::Nothing;
        }
        let mut secret = Zeroizing::new(String::with_capacity(MAX_PASSWORD));
        secret.push_str(&self.password);
        self.stage = Stage::Checking;
        self.checking = Some(now);
        self.open.shield = false;
        if let Some(parked) = self.parked.take() {
            if parked.send(secret).is_ok() {
                return Submission::Sent;
            }
            return Submission::Nothing;
        }
        self.attempt += 1;
        let cancel = Cancel::default();
        self.cancel = Some(cancel.clone());
        Submission::Spawn(self.attempt, secret, cancel)
    }

    pub fn report(&mut self, attempt: u64, report: &Report, now: Instant) -> bool {
        if attempt != self.attempt {
            return false;
        }
        if report.outcome == Outcome::Asked {
            let missed = self.face == Some(Face::Looking);
            if missed {
                self.face = Some(Face::Missed);
            }
            return missed;
        }
        let by_face = self.stage != Stage::Checking && self.face.is_some();
        if self.stage != Stage::Checking && !by_face {
            return false;
        }
        self.cancel = None;
        self.parked = None;
        self.checking = None;
        self.password.clear();
        self.open.reveal = false;
        if !by_face {
            self.face = None;
        }
        match &report.outcome {
            Outcome::Asked => {}
            Outcome::Success if by_face => {
                self.face = Some(Face::Allowed);
                self.stage = Stage::Done;
                self.done = Some(now);
                self.resolve(true);
            }
            Outcome::Success => {
                self.stage = Stage::Done;
                self.done = Some(now);
                self.resolve(true);
            }
            Outcome::Failure | Outcome::Broken(_) if by_face => {
                tracing::warn!(outcome = ?report.outcome, "the face check ended before asking for a password");
                self.face = None;
                self.face_mode = false;
                self.broken = true;
                self.stage = Stage::Wrong;
            }
            Outcome::Failure => {
                self.failures = self.failures.saturating_add(1);
                self.shaken = Some(now);
                self.said = said(report);
                if let Some(text) = locked_out(report) {
                    self.note = Some(text);
                    self.stage = Stage::Locked;
                } else if self.failures >= ATTEMPTS {
                    self.stage = Stage::Locked;
                } else {
                    self.stage = Stage::Wrong;
                }
            }
            Outcome::Broken(reason) => {
                tracing::warn!(reason, "the polkit helper could not check the password");
                self.broken = true;
                self.shaken = Some(now);
                self.stage = Stage::Wrong;
            }
        }
        true
    }

    fn resolve(&mut self, granted: bool) {
        if let Some(answer) = self.answer.take() {
            answer.send(granted);
        }
    }

    pub fn dismiss(&mut self) {
        self.end_conversation();
        self.resolve(false);
    }

    #[must_use]
    pub fn wants_face(&self) -> bool {
        self.face_mode && self.parked.is_none() && self.stage == Stage::Wrong && !self.broken
    }

    pub fn control(&mut self, control: Control) -> Step {
        match control {
            Control::Close | Control::Cancel | Control::Understood => Step::Close,
            Control::Face if self.face == Some(Face::Missed) && self.editable() => Step::Face,
            Control::Reveal if self.editable() => {
                self.open.reveal = !self.open.reveal;
                Step::Changed
            }
            Control::Shield => {
                self.open.shield = !self.open.shield;
                Step::Changed
            }
            Control::Details if !matches!(self.stage, Stage::Done | Stage::Locked) => {
                self.open.details = !self.open.details;
                Step::Changed
            }
            Control::Field | Control::Reveal | Control::Submit | Control::Details | Control::Face => Step::Nothing,
        }
    }

    pub fn escape(&mut self) -> Step {
        if self.open.shield {
            self.open.shield = false;
            return Step::Changed;
        }
        Step::Close
    }

    #[must_use]
    pub fn finished(&self, now: Instant) -> bool {
        self.done.is_some_and(|at| now.saturating_duration_since(at) >= DONE_HOLD)
    }

    #[must_use]
    pub fn is_animating(&self, now: Instant) -> bool {
        self.stage == Stage::Checking
            || self.done.is_some()
            || self.shaken.is_some_and(|at| now.saturating_duration_since(at) < glide_theme::motion::t3())
    }

    #[must_use]
    pub const fn motion(&self) -> Motion {
        Motion { shaken: self.shaken, checking: self.checking }
    }

    #[must_use]
    pub fn view(&self, caps_lock: bool) -> View {
        let hint = match self.stage {
            Stage::Checking => Hint::Checking,
            Stage::Wrong if self.broken => Hint::Broken,
            Stage::Wrong => {
                let left = ATTEMPTS.saturating_sub(self.failures);
                self.said.clone().map_or(Hint::Wrong { left }, |text| Hint::Said { text, left })
            }
            _ if caps_lock => Hint::CapsLock,
            _ => Hint::Keys,
        };
        let program = self
            .request
            .program
            .clone()
            .or_else(|| self.exe.clone())
            .map(|path| self.request.caller.map_or_else(|| path.clone(), |pid| format!("{path} · pid {pid}")));
        View {
            stage: self.stage,
            app: self.app.clone(),
            icon: self.icon.clone(),
            message: self.request.message.clone(),
            user: self.request.user.clone(),
            display: self.display.clone().unwrap_or_else(|| self.request.user.clone()),
            action: self.request.action.clone(),
            program,
            bullets: self.password.chars().count(),
            shown: self.open.reveal.then(|| self.password.to_string()),
            details: self.open.details,
            shield: self.open.shield,
            hint,
            note: self.note.clone(),
            ready: self.editable() && !self.password.is_empty(),
            face: self.face,
        }
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        self.dismiss();
    }
}

pub type Attempt = (u64, Report);

#[derive(Default)]
pub struct Polkit {
    pub prompt: Option<Prompt>,
    queue: Vec<(Request, oneshot::Sender<bool>)>,
    reports: Option<Arc<dyn Fn(Attempt) + Send + Sync>>,
}

impl Polkit {
    pub fn attach(&mut self, reports: impl Fn(Attempt) + Send + Sync + 'static) {
        self.reports = Some(Arc::new(reports));
    }
}

fn read_process(pid: i32) -> (Option<String>, Option<String>) {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok().and_then(|path| path.to_str().map(str::to_string));
    let argv0 = std::fs::read(format!("/proc/{pid}/cmdline"))
        .ok()
        .and_then(|bytes| String::from_utf8(bytes.split(|b| *b == 0).next()?.to_vec()).ok())
        .filter(|arg| !arg.is_empty());
    (exe, argv0)
}

impl crate::GlideState {
    pub fn handle_polkit(&mut self, event: Event) {
        match event {
            Event::Begin(request, answer) => {
                tracing::info!(action = request.action, user = request.user, "polkit asks for authentication");
                if self.screen_locked() {
                    answer.send(false);
                    return;
                }
                if self.session.polkit.prompt.is_some() {
                    self.session.polkit.queue.push((request, answer));
                    return;
                }
                self.open_polkit(request, answer);
            }
            Event::Cancel(cookie) => {
                self.session.polkit.queue.retain(|(request, _)| request.cookie != cookie);
                if self.session.polkit.prompt.as_ref().is_some_and(|prompt| prompt.request.cookie == cookie) {
                    tracing::info!("polkit withdrew the authentication request");
                    self.close_polkit();
                }
            }
        }
    }

    fn open_polkit(&mut self, request: Request, answer: oneshot::Sender<bool>) {
        if self.switcher_open() {
            self.cancel_switcher();
        }
        self.cancel_power_dialog();
        self.power_dialog = None;
        self.cancel_share_picker();
        self.session.share_picker = None;
        if self.shot_active() {
            self.cancel_shot();
        }
        let mut prompt = Prompt::new(request, answer);
        let (exe, argv0) = prompt.request.caller.map(read_process).unwrap_or_default();
        let app = self.app_directory.index().and_then(|index| index.match_process(exe.as_deref(), argv0.as_deref()));
        prompt.app = app.map(|app| app.name.clone()).filter(|name| !name.trim().is_empty());
        prompt.icon = app.map(|app| app.id.clone());
        prompt.exe = exe;
        let login = crate::greeter::current_user(&self.topbar.system_status().user_name);
        if login.username == prompt.request.user {
            prompt.display = Some(login.display_name).filter(|name| !name.trim().is_empty());
        }
        prompt.face_mode = glide_config::facekey::pam_enabled(glide_config::facekey::PamService::Polkit)
            && glide_config::facekey::enrolled(&prompt.request.user);
        self.session.polkit.prompt = Some(prompt);
        self.start_polkit_face();
        self.sync_polkit();
    }

    fn start_polkit_face(&mut self) {
        let Some(reports) = self.session.polkit.reports.clone() else {
            return;
        };
        let Some(prompt) = self.session.polkit.prompt.as_mut() else {
            return;
        };
        let Some((attempt, password, cancel)) = prompt.begin_face() else {
            return;
        };
        let (user, cookie) = (prompt.request.user.clone(), prompt.request.cookie.clone());
        let asked = Arc::clone(&reports);
        let spawned = std::thread::Builder::new().name("glide-polkit-face".into()).spawn(move || {
            let notify = || asked((attempt, Report { outcome: Outcome::Asked, errors: Vec::new(), notes: Vec::new() }));
            let report = crate::polkit_helper::authenticate_ahead(&user, &cookie, notify, &password, &cancel);
            reports((attempt, report));
        });
        if let Err(err) = spawned {
            tracing::error!(%err, "could not start the polkit face thread");
            prompt.face_mode = false;
            let broken = Report { outcome: Outcome::Broken("no thread".into()), errors: Vec::new(), notes: Vec::new() };
            prompt.report(attempt, &broken, Instant::now());
        }
    }

    pub fn close_polkit(&mut self) {
        if let Some(mut prompt) = self.session.polkit.prompt.take() {
            prompt.dismiss();
        }
        let locked = self.screen_locked();
        let queue = &mut self.session.polkit.queue;
        let next = (!locked && !queue.is_empty()).then(|| queue.remove(0));
        if let Some((request, answer)) = next {
            self.open_polkit(request, answer);
        } else {
            self.sync_polkit();
        }
    }

    pub fn cancel_all_polkit(&mut self) {
        for (_, answer) in self.session.polkit.queue.drain(..) {
            answer.send(false);
        }
        if self.session.polkit.prompt.is_some() {
            self.close_polkit();
        }
    }

    pub fn sync_polkit(&mut self) {
        let caps = self.seat.get_keyboard().is_some_and(|keyboard| keyboard.modifier_state().caps_lock);
        let prompt = self.session.polkit.prompt.as_ref();
        let view = prompt.map(|prompt| prompt.view(caps));
        let motion = prompt.map(Prompt::motion).unwrap_or_default();
        if self.topbar.set_polkit(view, motion) {
            self.queue_redraw();
        }
    }

    #[must_use]
    pub fn polkit_focused(&self) -> bool {
        self.session.polkit.prompt.is_some() && self.topbar.polkit_shown()
    }

    pub fn polkit_key(&mut self, key: Input) {
        let Some(prompt) = self.session.polkit.prompt.as_mut() else {
            return;
        };
        let changed = match key {
            Input::Type(ch) => prompt.type_char(ch),
            Input::Backspace => prompt.backspace(),
            Input::Clear => prompt.clear(),
            Input::Submit => return self.submit_polkit(),
            Input::Escape => match prompt.escape() {
                Step::Close => return self.close_polkit(),
                Step::Changed => true,
                Step::Nothing | Step::Face => false,
            },
        };
        if changed {
            self.sync_polkit();
        }
    }

    pub fn polkit_control(&mut self, control: Control) {
        if control == Control::Submit {
            return self.submit_polkit();
        }
        let Some(prompt) = self.session.polkit.prompt.as_mut() else {
            return;
        };
        match prompt.control(control) {
            Step::Close => self.close_polkit(),
            Step::Changed => self.sync_polkit(),
            Step::Face => {
                self.start_polkit_face();
                self.sync_polkit();
            }
            Step::Nothing => {}
        }
    }

    fn submit_polkit(&mut self) {
        let Some(reports) = self.session.polkit.reports.clone() else {
            return;
        };
        let Some(prompt) = self.session.polkit.prompt.as_mut() else {
            return;
        };
        let (attempt, secret, cancel) = match prompt.submit(Instant::now()) {
            Submission::Nothing => return,
            Submission::Sent => return self.sync_polkit(),
            Submission::Spawn(attempt, secret, cancel) => (attempt, secret, cancel),
        };
        let (user, cookie) = (prompt.request.user.clone(), prompt.request.cookie.clone());
        let spawned = std::thread::Builder::new().name("glide-polkit-helper".into()).spawn(move || {
            let report = crate::polkit_helper::authenticate(&user, &cookie, &secret, &cancel);
            drop(secret);
            reports((attempt, report));
        });
        if let Err(err) = spawned {
            tracing::error!(%err, "could not start the polkit helper thread");
            let broken =
                Report { outcome: Outcome::Broken("no helper thread".into()), errors: Vec::new(), notes: Vec::new() };
            prompt.report(attempt, &broken, Instant::now());
        }
        self.sync_polkit();
    }

    pub fn handle_polkit_report(&mut self, (attempt, report): Attempt) {
        let now = Instant::now();
        let Some(prompt) = self.session.polkit.prompt.as_mut() else {
            return;
        };
        if !prompt.report(attempt, &report, now) {
            return;
        }
        tracing::info!(outcome = ?report.outcome, "polkit authentication step");
        if prompt.wants_face() {
            self.start_polkit_face();
        }
        self.sync_polkit();
    }

    pub fn tick_polkit(&mut self) -> bool {
        let now = Instant::now();
        let Some(prompt) = self.session.polkit.prompt.as_ref() else {
            return false;
        };
        if prompt.finished(now) {
            self.close_polkit();
            return true;
        }
        prompt.is_animating(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            cookie: "c".into(),
            action: "org.freedesktop.timedate1.set-time".into(),
            message: "Authentication is required to set the system time.".into(),
            icon: String::new(),
            user: "artem".into(),
            caller: Some(42),
            program: None,
        }
    }

    fn answered(receiver: oneshot::Receiver<bool>) -> Option<bool> {
        use std::task::{Context, Poll, Waker};
        let mut receiver = std::pin::pin!(receiver);
        match std::future::Future::poll(receiver.as_mut(), &mut Context::from_waker(Waker::noop())) {
            Poll::Ready(answer) => answer,
            Poll::Pending => panic!("not answered"),
        }
    }

    fn report(outcome: Outcome) -> Report {
        Report { outcome, errors: Vec::new(), notes: Vec::new() }
    }

    fn typed(prompt: &mut Prompt, text: &str) {
        for ch in text.chars() {
            assert!(prompt.type_char(ch));
        }
    }

    #[test]
    fn three_wrong_passwords_lock_the_request_and_each_one_clears_the_field() {
        let (sender, receiver) = oneshot::channel();
        let mut prompt = Prompt::new(request(), sender);
        let now = Instant::now();
        assert!(prompt.submit(now).is_none(), "an empty field submits nothing");
        for left in [2, 1] {
            typed(&mut prompt, "nope");
            let (attempt, secret, _) = prompt.submit(now).expect("submitted");
            assert_eq!(secret.as_str(), "nope");
            assert!(!prompt.type_char('x'), "the field is locked while checking");
            assert!(prompt.report(attempt, &report(Outcome::Failure), now));
            assert_eq!(prompt.stage(), Stage::Wrong);
            let view = prompt.view(false);
            assert_eq!((view.bullets, view.hint), (0, Hint::Wrong { left }));
        }
        typed(&mut prompt, "nope");
        let (attempt, _, _) = prompt.submit(now).expect("submitted");
        assert!(!prompt.report(attempt + 1, &report(Outcome::Success), now), "a stale attempt is ignored");
        prompt.report(attempt, &report(Outcome::Failure), now);
        assert_eq!(prompt.stage(), Stage::Locked);
        assert_eq!(prompt.control(Control::Understood), Step::Close);
        drop(prompt);
        assert_eq!(answered(receiver), Some(false));
    }

    #[test]
    fn a_lockout_message_from_pam_locks_at_once_and_success_answers_yes() {
        let (sender, _receiver) = oneshot::channel();
        let mut prompt = Prompt::new(request(), sender);
        let now = Instant::now();
        typed(&mut prompt, "x");
        let (attempt, _, _) = prompt.submit(now).expect("submitted");
        let locked = Report {
            outcome: Outcome::Failure,
            errors: Vec::new(),
            notes: vec!["The account is locked due to 3 failed logins.".into()],
        };
        prompt.report(attempt, &locked, now);
        assert_eq!(prompt.stage(), Stage::Locked);
        assert!(prompt.view(false).note.is_some_and(|note| note.contains("locked")));

        let (sender, receiver) = oneshot::channel();
        let mut prompt = Prompt::new(request(), sender);
        typed(&mut prompt, "glide");
        let (attempt, _, _) = prompt.submit(now).expect("submitted");
        prompt.report(attempt, &report(Outcome::Success), now);
        assert_eq!(answered(receiver), Some(true));
        assert!(!prompt.finished(now) && prompt.finished(now + DONE_HOLD));
    }

    #[test]
    fn other_pam_messages_are_shown_as_the_hint_and_attempts_keep_counting() {
        let (sender, _receiver) = oneshot::channel();
        let mut prompt = Prompt::new(request(), sender);
        let now = Instant::now();
        typed(&mut prompt, "x");
        let (attempt, _, _) = prompt.submit(now).expect("submitted");
        let failed = Report {
            outcome: Outcome::Failure,
            errors: vec!["Authentication service cannot\nretrieve data".into()],
            notes: vec!["Place your finger on the reader".into()],
        };
        prompt.report(attempt, &failed, now);
        assert_eq!(prompt.stage(), Stage::Wrong);
        let text = "Authentication service cannot retrieve data".to_string();
        assert_eq!(prompt.view(false).hint, Hint::Said { text, left: 2 });
        typed(&mut prompt, "x");
        let (attempt, _, _) = prompt.submit(now).expect("submitted");
        prompt.report(attempt, &report(Outcome::Failure), now);
        assert_eq!(prompt.view(false).hint, Hint::Wrong { left: 1 }, "a bare failure says nothing extra");
        typed(&mut prompt, "x");
        let (attempt, _, _) = prompt.submit(now).expect("submitted");
        prompt.report(attempt, &report(Outcome::Failure), now);
        assert_eq!(prompt.stage(), Stage::Locked, "the third failure still locks");
    }

    #[test]
    fn only_a_real_lockout_message_locks_at_once() {
        for text in [
            "The account is locked due to 3 failed logins. (10 minutes left to unlock)",
            "Account locked due to 5 failed logins",
            "Обліковий запис заблоковано (5 хв до розблокування)",
        ] {
            assert!(is_lockout(text), "{text}");
        }
        for text in ["Place your finger on the reader", "Password expired", "Last login: Mon 10 minutes ago"] {
            assert!(!is_lockout(text), "{text}");
        }
    }

    #[test]
    fn escape_closes_the_shield_first_and_the_view_never_prints_the_password() {
        let (sender, _receiver) = oneshot::channel();
        let mut prompt = Prompt::new(request(), sender);
        typed(&mut prompt, "hunter2");
        assert_eq!(prompt.control(Control::Shield), Step::Changed);
        assert_eq!(prompt.escape(), Step::Changed);
        assert_eq!(prompt.escape(), Step::Close);
        assert_eq!(prompt.view(false).shown, None);
        prompt.control(Control::Reveal);
        let view = prompt.view(true);
        assert_eq!(view.shown.as_deref(), Some("hunter2"));
        assert_eq!(view.hint, Hint::CapsLock);
        assert!(!format!("{view:?}").contains("hunter2"));
        assert!(!format!("{prompt:?}").contains("hunter2"));
        assert_eq!(view.program, None);
    }

    #[test]
    fn a_broken_helper_does_not_count_as_a_wrong_password() {
        let (sender, _receiver) = oneshot::channel();
        let mut prompt = Prompt::new(request(), sender);
        typed(&mut prompt, "x");
        let (attempt, _, _) = prompt.submit(Instant::now()).expect("submitted");
        prompt.report(attempt, &report(Outcome::Broken("gone".into())), Instant::now());
        assert_eq!(prompt.view(false).hint, Hint::Broken);
        typed(&mut prompt, "y");
        assert_eq!(prompt.view(false).hint, Hint::Keys);
        assert_eq!(prompt.failures, 0);
    }

    fn face_prompt() -> (Prompt, oneshot::Receiver<bool>) {
        let (sender, receiver) = oneshot::channel();
        let mut prompt = Prompt::new(request(), sender);
        prompt.face_mode = true;
        (prompt, receiver)
    }

    #[test]
    fn a_face_that_passes_before_any_question_allows_without_a_password() {
        let (mut prompt, receiver) = face_prompt();
        let (attempt, _password, _) = prompt.begin_face().expect("the conversation starts ahead");
        assert_eq!(prompt.view(false).face, Some(Face::Looking));
        assert_eq!(prompt.stage(), Stage::Ask, "the field stays usable while the camera looks");
        assert!(prompt.report(attempt, &report(Outcome::Success), Instant::now()));
        assert_eq!((prompt.stage(), prompt.view(false).face), (Stage::Done, Some(Face::Allowed)));
        assert_eq!(answered(receiver), Some(true));
    }

    #[test]
    fn a_miss_parks_the_conversation_and_the_password_goes_down_the_same_one() {
        let (mut prompt, receiver) = face_prompt();
        let (attempt, password, _) = prompt.begin_face().expect("started");
        assert!(prompt.report(attempt, &report(Outcome::Asked), Instant::now()));
        assert_eq!(prompt.view(false).face, Some(Face::Missed));
        assert_eq!(prompt.failures, 0, "a miss is not a wrong password");

        typed(&mut prompt, "hunter2");
        assert!(matches!(prompt.submit(Instant::now()), Submission::Sent), "no second helper is started");
        assert_eq!(password.try_recv().expect("the parked thread gets it").as_str(), "hunter2");
        assert_eq!(prompt.stage(), Stage::Checking);

        assert!(prompt.report(attempt, &report(Outcome::Failure), Instant::now()));
        assert_eq!((prompt.stage(), prompt.failures), (Stage::Wrong, 1));
        assert!(prompt.wants_face(), "after a wrong password the next conversation starts ahead again");
        let (next, _password, _) = prompt.begin_face().expect("again");
        assert!(next > attempt);
        assert!(!prompt.report(attempt, &report(Outcome::Success), Instant::now()), "the old attempt is gone");
        drop(receiver);
    }

    #[test]
    fn retrying_the_face_drops_the_parked_conversation_and_a_helper_that_breaks_turns_face_off() {
        let (mut prompt, _receiver) = face_prompt();
        let (attempt, password, _) = prompt.begin_face().expect("started");
        prompt.report(attempt, &report(Outcome::Asked), Instant::now());
        assert_eq!(prompt.control(Control::Face), Step::Face);
        let (retry, _again, _) = prompt.begin_face().expect("a fresh conversation");
        assert!(password.recv().is_err(), "the parked thread wakes and ends its conversation");
        assert_eq!(prompt.view(false).face, Some(Face::Looking));
        assert_eq!(prompt.control(Control::Face), Step::Nothing, "no retry while looking");

        prompt.report(retry, &report(Outcome::Broken("no helper".into())), Instant::now());
        assert_eq!(prompt.view(false).hint, Hint::Broken);
        assert!(!prompt.face_mode && !prompt.wants_face(), "a broken face path falls back to the password");
        typed(&mut prompt, "x");
        assert!(matches!(prompt.submit(Instant::now()), Submission::Spawn(..)));
    }

    #[test]
    fn without_face_mode_nothing_starts_ahead() {
        let (sender, _receiver) = oneshot::channel();
        let mut prompt = Prompt::new(request(), sender);
        assert!(prompt.begin_face().is_none());
        assert_eq!(prompt.view(false).face, None);
    }
}
