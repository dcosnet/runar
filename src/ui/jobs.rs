//! File-operation progress.
//!
//! Every copy, move, trash, restore, and delete registers a job. One that
//! is over quickly never reaches the screen — nothing flashes by. One
//! that takes longer gets a row here: what it is doing, a progress bar,
//! the file it is on, and a Cancel button. When it ends, the row reports
//! the outcome for a few seconds and then goes away.
//!
//! The row is not a dialog: the file manager stays fully usable while a
//! job runs.

use super::{format_size, Message};
use crate::ops::{JobHandle, JobProgress};
use iced::widget::{button, column, container, progress_bar, row, text, Space};
use iced::{Alignment, Color, Element, Length, Theme};
use std::time::{Duration, Instant};

/// A job shorter than this is never put on screen.
pub const SHOW_AFTER: Duration = Duration::from_millis(400);
/// How long a finished job's result stays visible.
pub const LINGER: Duration = Duration::from_secs(6);

const TEXT: Color = Color::from_rgb(0.88, 0.88, 0.9);
const DIM: Color = Color::from_rgb(0.56, 0.56, 0.62);
const OK: Color = Color::from_rgb(0.55, 0.8, 0.55);
const STOPPED: Color = Color::from_rgb(0.9, 0.78, 0.42);
const FAILED: Color = Color::from_rgb(0.95, 0.5, 0.5);

/// How a job ended.
#[derive(Debug, Clone)]
pub enum JobEnd {
    Done,
    Cancelled,
    Failed(String),
}

/// One running or recently finished file operation.
pub struct Job {
    pub id: u64,
    pub title: String,
    /// The operation's end of the progress record and cancel flag.
    pub handle: JobHandle,
    pub started: Instant,
    /// Last progress read from the handle.
    pub progress: JobProgress,
    /// Cancel was asked for; the operation hasn't stopped yet.
    pub cancelling: bool,
    end: Option<JobEnd>,
    shown: bool,
    finished_at: Option<Instant>,
}

impl Job {
    pub fn new(id: u64, title: String) -> Self {
        Self {
            id,
            title,
            handle: JobHandle::default(),
            started: Instant::now(),
            progress: JobProgress::default(),
            cancelling: false,
            end: None,
            shown: false,
            finished_at: None,
        }
    }

    /// Take a fresh reading of the operation's progress, and put the job
    /// on screen once it has lasted long enough to be worth showing.
    pub fn poll(&mut self, now: Instant) {
        self.progress = self.handle.snapshot();
        if now.duration_since(self.started) >= SHOW_AFTER {
            self.shown = true;
        }
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    /// Still running: it can be cancelled.
    pub fn is_running(&self) -> bool {
        self.end.is_none()
    }

    /// True if the job ended without ever being shown (so it should just
    /// be dropped, unseen).
    pub fn is_unseen(&self) -> bool {
        !self.shown
    }

    pub fn finish(&mut self, end: JobEnd) {
        self.end = Some(end);
        self.finished_at = Some(Instant::now());
        self.progress = self.handle.snapshot();
    }

    /// True once the result has been left on screen long enough.
    pub fn has_lingered(&self, now: Instant) -> bool {
        self.finished_at
            .is_some_and(|t| now.duration_since(t) >= LINGER)
    }

    /// The fraction of the work done: by bytes when they are known, since
    /// that moves smoothly inside a large file; by file count otherwise.
    fn fraction(&self) -> f32 {
        let p = &self.progress;
        if p.bytes_total > 0 {
            p.bytes_done as f32 / p.bytes_total as f32
        } else if p.files_total > 0 {
            p.files_done as f32 / p.files_total as f32
        } else {
            0.0
        }
    }
}

/// The progress rows for every job on screen.
pub fn strip(jobs: &[Job]) -> Element<'static, Message> {
    let mut list = column![].spacing(3).padding([4, 10]);

    for job in jobs.iter().filter(|j| j.is_shown()) {
        list = list.push(job_row(job));
    }

    container(list)
        .width(Length::Fill)
        .style(|_: &Theme| container::Style {
            background: Some(Color::from_rgb(0.115, 0.115, 0.125).into()),
            border: iced::Border {
                color: Color::from_rgb(0.25, 0.25, 0.28),
                width: 1.0,
                radius: 0.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn job_row(job: &Job) -> Element<'static, Message> {
    let p = &job.progress;

    let mut counts = String::new();
    if p.files_total > 0 {
        counts.push_str(&format!("{} / {} files", p.files_done, p.files_total));
    }
    if p.bytes_total > 0 {
        if !counts.is_empty() {
            counts.push_str("  ·  ");
        }
        counts.push_str(&format!(
            "{} / {}",
            format_size(p.bytes_done),
            format_size(p.bytes_total)
        ));
    }

    // What became of the job, once it is over.
    let (verdict, color) = match &job.end {
        None if job.cancelling => ("cancelling…".to_string(), STOPPED),
        None => (String::new(), DIM),
        Some(JobEnd::Done) => ("done".to_string(), OK),
        Some(JobEnd::Cancelled) => ("cancelled".to_string(), STOPPED),
        Some(JobEnd::Failed(e)) => (shorten(e, 110), FAILED),
    };

    let control: Element<'static, Message> = match (&job.end, job.cancelling) {
        (None, false) => button(text("Cancel").size(11).color(TEXT))
            .padding([3, 10])
            .style(cancel_style)
            .on_press(Message::JobCancel(job.id))
            .into(),
        (None, true) => text("stopping…").size(11).color(DIM).into(),
        (Some(_), _) => button(text("x").size(11).color(DIM))
            .padding([3, 8])
            .style(cancel_style)
            .on_press(Message::JobDismiss(job.id))
            .into(),
    };

    row![
        text(shorten(&job.title, 52)).size(12).color(TEXT),
        progress_bar(0.0..=1.0, job.fraction())
            .width(Length::Fixed(150.0))
            .height(Length::Fixed(8.0)),
        text(counts).size(11).color(DIM),
        text(p.current.as_deref().and_then(name_of).map(|n| shorten(&n, 44)).unwrap_or_default())
            .size(11)
            .color(DIM),
        Space::new(Length::Fill, 0),
        text(verdict).size(11).color(color),
        control,
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .into()
}

/// The last component of a path, for showing which file is being worked on.
fn name_of(path: &std::path::Path) -> Option<String> {
    path.file_name().map(|n| n.to_string_lossy().into_owned())
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

fn cancel_style(_: &Theme, status: button::Status) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered);
    button::Style {
        background: if hovered {
            Some(Color::from_rgb(0.30, 0.24, 0.24).into())
        } else {
            None
        },
        border: iced::Border {
            color: Color::from_rgb(0.36, 0.36, 0.40),
            width: 1.0,
            radius: 3.0.into(),
        },
        ..button::Style::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_is_only_shown_once_it_has_lasted_a_while() {
        let mut job = Job::new(1, "Copying".into());
        assert!(job.is_unseen());

        // Over quickly: it never reaches the screen, so nothing flashes by.
        job.poll(job.started + SHOW_AFTER - Duration::from_millis(1));
        assert!(job.is_unseen());

        job.poll(job.started + SHOW_AFTER);
        assert!(job.is_shown());
        assert!(job.is_running());
    }

    #[test]
    fn a_finished_job_stays_a_while_then_expires() {
        let mut job = Job::new(2, "Copying".into());
        job.poll(job.started + SHOW_AFTER);
        job.finish(JobEnd::Done);

        assert!(!job.is_running());
        let finished = job.finished_at.expect("finish stamps the time");
        assert!(!job.has_lingered(finished + LINGER - Duration::from_millis(1)));
        assert!(job.has_lingered(finished + LINGER));
    }

    #[test]
    fn the_bar_follows_bytes_when_they_are_known() {
        let mut job = Job::new(3, "Copying".into());
        // No sizes (a same-filesystem move, say): count files instead.
        job.progress.files_done = 1;
        job.progress.files_total = 4;
        assert_eq!(job.fraction(), 0.25);

        // With sizes, bytes decide: they move smoothly inside one big file.
        job.progress.files_done = 4;
        job.progress.bytes_done = 1;
        job.progress.bytes_total = 4;
        assert_eq!(job.fraction(), 0.25);

        job.progress.bytes_done = 3;
        assert_eq!(job.fraction(), 0.75);
    }

    #[test]
    fn nothing_to_measure_reads_as_no_progress() {
        let job = Job::new(4, "Emptying trash".into());
        assert_eq!(job.fraction(), 0.0);
    }
}
