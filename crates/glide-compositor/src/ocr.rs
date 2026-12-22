use std::{
    io::Write,
    process::{Command, Stdio},
};

use smithay::reexports::calloop::channel;

use crate::{
    GlideState,
    i18n::{Key, t},
};

pub const COPY_TEXT: &str = "copy-screenshot-text";
const PROGRAM: &str = "tesseract";
const WANTED: [&str; 2] = ["ukr", "eng"];

fn pick_languages(listed: &str) -> Option<String> {
    let available: Vec<&str> = listed.lines().skip(1).map(str::trim).collect();
    let picked: Vec<&str> = WANTED.into_iter().filter(|lang| available.contains(lang)).collect();
    (!picked.is_empty()).then(|| picked.join("+"))
}

fn recognise(png: &[u8]) -> std::io::Result<String> {
    let listed = Command::new(PROGRAM).arg("--list-langs").stdin(Stdio::null()).output()?;
    let mut command = Command::new(PROGRAM);
    command.args(["stdin", "stdout"]);
    if let Some(languages) = pick_languages(&String::from_utf8_lossy(&listed.stdout)) {
        command.args(["-l", &languages]);
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(png)?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!("{PROGRAM} ended with {}", output.status)));
    }
    Ok(tidy(&String::from_utf8_lossy(&output.stdout)))
}

fn tidy(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().map(|line| line.trim_matches(['\u{c}', ' '])).collect();
    lines.dedup_by(|line, before| line.is_empty() && before.is_empty());
    lines.join("\n").trim().to_string()
}

impl GlideState {
    pub fn copy_screenshot_text(&mut self) {
        self.notifications.dismiss(crate::screenshot_ui::NOTICE_ID);
        self.queue_redraw();
        let Some(png) = self.session.last_shot_png.clone() else {
            return;
        };
        let (sender, receiver) = channel::channel();
        let inserted = self.loop_handle.insert_source(receiver, |event, (), state| {
            if let channel::Event::Msg(result) = event {
                state.screenshot_text_read(result);
            }
        });
        if let Err(err) = inserted {
            tracing::error!(?err, "could not watch the text recognition");
            return;
        }
        let work = move || {
            let _ = sender.send(recognise(&png));
        };
        if let Err(err) = std::thread::Builder::new().name("glide-ocr".into()).spawn(work) {
            tracing::error!(?err, "could not start the text recognition");
        }
    }

    fn screenshot_text_read(&mut self, result: std::io::Result<String>) {
        let (summary, body) = match result {
            Ok(text) if text.is_empty() => (Key::ShotTextNone, String::new()),
            Ok(text) => {
                self.copy_to_clipboard(&text);
                (Key::ShotTextCopied, text)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (Key::ShotTextMissing, String::new()),
            Err(err) => {
                tracing::warn!(%err, "could not read the text of a screenshot");
                (Key::ShotTextFailed, String::new())
            }
        };
        self.screenshot_notice(t(summary), body, Vec::new(), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_installed_languages_are_asked_for() {
        assert_eq!(pick_languages("List (3):\neng\nosd\nukr\n").as_deref(), Some("ukr+eng"));
        assert_eq!(pick_languages("List (1):\neng\n").as_deref(), Some("eng"));
        assert_eq!(pick_languages("List (0):\n"), None);
    }

    #[test]
    fn recognised_text_loses_page_breaks_and_runs_of_blank_lines() {
        assert_eq!(tidy("One  \n\n\n\nTwo\n\u{c}"), "One\n\nTwo");
        assert_eq!(tidy(" \n\u{c}"), "");
    }
}
