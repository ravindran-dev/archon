//! A quiet progress indicator for steps that would otherwise dump a wall of
//! subprocess text (`git clone`, `makepkg`). Uses a restrained Braille spinner
//! on a terminal and stays silent in piped output and CI logs.

use std::io::IsTerminal;
use std::time::Duration;

use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub struct Spinner {
    bar: ProgressBar,
}

impl Spinner {
    /// Starts an animated spinner with `label` as the trailing message.
    /// Draws nothing at all when stderr isn't a terminal (piped output,
    /// logs) — a scrolling wall of spinner frames in a log file helps no
    /// one.
    pub fn start(label: impl Into<String>) -> Self {
        let label = label.into();
        crate::telemetry::stage(&label);
        let target = if !crate::telemetry::enabled()
            && std::io::stderr().is_terminal()
            && std::env::var_os("TERM").as_deref() != Some("dumb".as_ref())
        {
            ProgressDrawTarget::stderr()
        } else {
            ProgressDrawTarget::hidden()
        };
        let bar = ProgressBar::with_draw_target(None, target);
        let template = if !crate::color::allows_color() {
            "{spinner} [{elapsed_precise}] {msg}"
        } else {
            "{spinner:.cyan} [{elapsed_precise}] {msg}"
        };
        bar.set_style(
            ProgressStyle::with_template(template)
                .expect("static spinner template is valid")
                .tick_strings(SPINNER_FRAMES),
        );
        bar.set_message(label);
        bar.enable_steady_tick(Duration::from_millis(100));
        Self { bar }
    }

    /// Two real makepkg stages; compilation itself has no universal percent.
    pub fn build(label: impl Into<String>, completed_stages: u64) -> Self {
        let spinner = Self::start(label);
        spinner.bar.set_length(2);
        spinner.bar.set_position(completed_stages);
        let template = if crate::color::allows_color() {
            "{spinner:.cyan} [{elapsed_precise}] [{bar:16.cyan}] {pos}/{len} stages · {msg}"
        } else {
            "{spinner} [{elapsed_precise}] [{bar:16}] {pos}/{len} stages · {msg}"
        };
        spinner.bar.set_style(
            ProgressStyle::with_template(template)
                .expect("static build template is valid")
                .progress_chars("━╸─")
                .tick_strings(SPINNER_FRAMES),
        );
        spinner
    }

    pub fn set_message(&self, message: impl Into<String>) {
        let message = message.into();
        if crate::telemetry::enabled() {
            crate::telemetry::send(crate::telemetry::Event::Activity(message));
        } else {
            self.bar.set_message(message);
        }
    }

    pub fn clear(self) {
        self.bar.finish_and_clear();
    }

    /// Stops the spinner and prints a green checkmark line in its place.
    pub fn success(self, msg: impl AsRef<str>) {
        self.bar.finish_and_clear();
        println!("{} {}", crate::color::bold_green("✓"), msg.as_ref());
    }

    /// Stops the spinner and prints a red cross line in its place. Use
    /// when the underlying step failed — callers still print full details
    /// (e.g. captured subprocess output) separately.
    pub fn fail(self, msg: impl AsRef<str>) {
        self.bar.finish_and_clear();
        println!("{} {}", crate::color::red("✗"), msg.as_ref());
    }
}
