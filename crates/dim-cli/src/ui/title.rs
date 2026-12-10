use std::time::{Duration, Instant};

use crate::ui::status::Status;

pub const BASE: &str = "DIM";
const TOPIC_MAX_CHARS: usize = 20;
const SPINNER: [char; 4] = ['◐', '◓', '◑', '◒'];
const SPINNER_FRAME_INTERVAL: Duration = Duration::from_millis(120);
const WAITING: char = '●';
const ENV_KEY: &str = "DIM_TERMINAL_TITLE";

fn marks(program_status: bool) -> bool {
    let forced = std::env::var(ENV_KEY).is_ok_and(|v| v.trim().eq_ignore_ascii_case("always"));
    !program_status || forced
}

pub fn apple_terminal() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    std::env::var("TERM_PROGRAM").is_ok_and(|v| v == "Apple_Terminal") || term.starts_with("nsterm")
}

pub fn sequence(text: &str, apple: bool) -> Vec<u8> {
    let osc = if apple { 2 } else { 0 };
    format!("\x1b]{osc};{text}\x07").into_bytes()
}

pub fn topic(message: &str) -> Option<String> {
    let line = message
        .split_whitespace()
        .map(|word| word.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() <= TOPIC_MAX_CHARS {
        return Some(line);
    }
    let mut cut: String = line.chars().take(TOPIC_MAX_CHARS - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    Some(cut)
}

fn text(status: &Status, topic: Option<&str>, elapsed: Duration, mark: bool) -> String {
    let mut title = String::new();
    if mark {
        match status {
            Status::Working => {
                let frame = (elapsed.as_millis() / SPINNER_FRAME_INTERVAL.as_millis()) as usize
                    % SPINNER.len();
                title.push(SPINNER[frame]);
                title.push(' ');
            }
            Status::Permission(_) | Status::Question => {
                title.push(WAITING);
                title.push(' ');
            }
            Status::Idle | Status::Done | Status::Error => {}
        }
    }
    title.push_str(BASE);
    if let Some(topic) = topic {
        title.push_str(" | ");
        title.push_str(topic);
    }
    title
}

#[derive(Debug)]
pub struct WindowTitle {
    apple: bool,
    mark: bool,
    started: Instant,
    shown: Option<String>,
}

impl WindowTitle {
    pub fn from_env(program_status: bool, now: Instant) -> Self {
        Self::new(apple_terminal(), marks(program_status), now)
    }

    fn new(apple: bool, mark: bool, now: Instant) -> Self {
        Self {
            apple,
            mark,
            started: now,
            shown: Some(BASE.to_owned()),
        }
    }

    pub fn report(
        &mut self,
        status: &Status,
        topic: Option<&str>,
        now: Instant,
    ) -> Option<Vec<u8>> {
        if *status != Status::Working {
            self.started = now;
        }
        let title = text(status, topic, now.duration_since(self.started), self.mark);
        if self.shown.as_deref() == Some(title.as_str()) {
            return None;
        }
        let bytes = sequence(&title, self.apple);
        self.shown = Some(title);
        Some(bytes)
    }

    pub fn forget(&mut self) {
        self.shown = None;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_title_names_the_product_and_the_topic() {
        assert_eq!(text(&Status::Idle, None, Duration::ZERO, true), "DIM");
        assert_eq!(
            text(&Status::Done, Some("fix login"), Duration::ZERO, true),
            "DIM | fix login"
        );
        assert_eq!(
            text(&Status::Question, Some("fix login"), Duration::ZERO, true),
            "● DIM | fix login"
        );
        assert_eq!(
            text(
                &Status::Permission("exec".into()),
                None,
                Duration::ZERO,
                true
            ),
            "● DIM"
        );
    }

    #[test]
    fn a_working_run_turns_the_spinner_once_a_frame() {
        let frames: Vec<String> = (0..5)
            .map(|i| text(&Status::Working, None, SPINNER_FRAME_INTERVAL * i, true))
            .collect();
        assert_eq!(frames, ["◐ DIM", "◓ DIM", "◑ DIM", "◒ DIM", "◐ DIM"]);
    }

    #[test]
    fn a_yielded_title_is_the_plain_text_and_turns_no_frames() {
        for status in [
            Status::Working,
            Status::Permission("exec".into()),
            Status::Question,
            Status::Idle,
            Status::Done,
            Status::Error,
        ] {
            for ms in [0, 130, 999] {
                assert_eq!(
                    text(&status, Some("hi"), Duration::from_millis(ms), false),
                    "DIM | hi",
                    "{status:?} {ms}"
                );
            }
        }
        let start = Instant::now();
        let mut title = WindowTitle::new(false, false, start);
        assert_eq!(
            title.report(&Status::Working, Some("hi"), start),
            Some(b"\x1b]0;DIM | hi\x07".to_vec())
        );
        for ms in [130, 260, 900] {
            assert_eq!(
                title.report(
                    &Status::Working,
                    Some("hi"),
                    start + Duration::from_millis(ms)
                ),
                None,
                "{ms}"
            );
        }
        assert_eq!(
            title.report(
                &Status::Permission("exec".into()),
                Some("hi"),
                start + Duration::from_millis(1000)
            ),
            None
        );
    }

    #[test]
    fn no_record_means_the_mark_stays() {
        assert!(marks(false));
    }

    #[test]
    fn a_topic_is_one_short_line() {
        assert_eq!(
            topic("  fix\nthe\tlogin  ").as_deref(),
            Some("fix the login")
        );
        assert_eq!(topic(" \n "), None);
        assert_eq!(topic("\x1b]0;x\x07ok").as_deref(), Some("]0;xok"));
        assert_eq!(
            topic("refactor the session host into ports").as_deref(),
            Some("refactor the sessio…")
        );
        assert_eq!(
            topic("把标题改成会话的第一条消息并加上一个转圈的加载动画").as_deref(),
            Some("把标题改成会话的第一条消息并加上一个转…")
        );
    }

    #[test]
    fn the_title_is_set_only_when_it_changes() {
        let start = Instant::now();
        let mut title = WindowTitle::new(false, true, start);
        assert_eq!(title.report(&Status::Idle, None, start), None);
        assert_eq!(
            title.report(&Status::Working, Some("hi"), start),
            Some(b"\x1b]0;\xe2\x97\x90 DIM | hi\x07".to_vec())
        );
        let later = start + Duration::from_millis(50);
        assert_eq!(title.report(&Status::Working, Some("hi"), later), None);
        let next = start + Duration::from_millis(130);
        assert_eq!(
            title.report(&Status::Working, Some("hi"), next),
            Some("\x1b]0;◓ DIM | hi\x07".as_bytes().to_vec())
        );
        title.forget();
        assert_eq!(
            title.report(&Status::Idle, Some("hi"), next),
            Some(b"\x1b]0;DIM | hi\x07".to_vec())
        );
        let mut apple = WindowTitle::new(true, true, start);
        assert_eq!(
            apple.report(&Status::Idle, Some("hi"), start),
            Some(b"\x1b]2;DIM | hi\x07".to_vec())
        );
    }
}
