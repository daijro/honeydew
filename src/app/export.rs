//! The exports in the app ([`crate::project_files::export`]): an export that goes ahead closes the Save dialog,
//! and an audio one renders behind the busy screen (`Overlay::Busy`) with the transport stopped: on a worker thread,
//! taken in before the screens each frame (#198; the web runs a slice a frame). A progress bar, its pass and an abort
//! X show over the busy screen.

use eframe::egui;

use super::HoneydewApp;
use crate::metrics::Metrics;
use crate::project_files::export::{Done, Exporting, Job, NO_AUDIO_RATE, Split, tags};
use crate::sample_cache;
use crate::ui::UiCtx;
use crate::ui::views::{self, Nav, Overlay};

fn dialog(o: &Overlay) -> bool {
    matches!(o, Overlay::SaveDialog { .. })
}

impl HoneydewApp {
    /// After the files, each frame: a closed Save dialog lets go of its state. An export that went ahead closes the
    /// dialog; an audio one starts rendering with the page's options, the samples loaded as a rebuild loads them, at
    /// the page's `Sample rate` (#181), else the project's sample rate where the song has one (PR #87), else the engine
    /// rate (no resampling; 44 100 Hz without an output), tagged with the song's metadata while `Write tags on export`
    /// is on (#139). An FLP's stems take no page rate.
    pub(super) fn export_started(&mut self, ctx: &egui::Context) {
        let Some(export) = self.files.take_export() else {
            if !self.nav.overlays.iter().any(dialog) {
                self.slots.export.dialog = None;
            }
            return;
        };
        self.nav.overlays.retain(|o| !dialog(o));
        self.slots.export.dialog = None;
        ctx.request_repaint();
        if !export.format.is_audio() && export.split != Split::Flp {
            return;
        }
        self.audio
            .samples
            .load(&self.song, &sample_cache::reader(&self.files));
        let page = self.slots.export.page;
        let picked = export.format.is_audio().then_some(page.rate);
        let rate = match (picked, self.song.sample_rate) {
            (Some(rate @ 1..), _) | (_, rate @ 1..) => rate,
            _ => self.audio.sample_rate().unwrap_or(NO_AUDIO_RATE),
        };
        let tags = match self.settings.write_tags {
            true => tags(&self.song),
            false => Vec::new(),
        };
        match Job::new(&self.song, &self.audio.samples, export, page, rate) {
            Ok(job) => {
                self.navigate(Nav::Open(Overlay::Busy { title: job.title() }));
                self.export = Some(Exporting::new(job.with_tags(tags)));
            }
            Err(error) => self.files.render_failed(&error),
        }
    }

    /// Before the screens: the render under way taken in ([`Exporting::poll`]), its stage's title on the busy screen (a
    /// stem's under `Exporting channel %d: %s`), and the transport stopped (its Stop goes out after the screens, as the
    /// play button's does). Each stem is written once encoded, and the file once the job is over; an error shows its
    /// message.
    pub(super) fn export_slice(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.export else {
            return;
        };
        self.main_screen.playing = false;
        // A stem that could not be written ends the export; its message is up.
        if !self.files.stem_write_failed() {
            let done = job.poll(ctx);
            // Away, the worker asks for the frames.
            if !job.away() {
                ctx.request_repaint();
            }
            let (export, title) = (job.export().clone(), job.title().to_owned());
            match done {
                None => return self.navigate(Nav::Open(Overlay::Busy { title })),
                Some(Done::Stem(name, bytes)) => {
                    self.files.write_stem(&export, &name, bytes);
                    return self.navigate(Nav::Open(Overlay::Busy { title }));
                }
                Some(Done::File(bytes)) => self.files.write_export(&export, bytes),
                Some(Done::Stems) => self.files.stems_rendered(),
                Some(Done::Rendered(song, stems)) => {
                    self.files.flp_rendered(&song, &export, &stems)
                }
                Some(Done::Failed(error)) => self.files.render_failed(&error),
            }
        }
        self.export_over(ctx);
    }

    /// The export under way is over: its busy screen goes. One still away stops, and its job comes back to be dropped.
    fn export_over(&mut self, ctx: &egui::Context) {
        self.export = None;
        ctx.request_repaint();
        self.nav
            .overlays
            .retain(|o| !matches!(o, Overlay::Busy { .. }));
    }

    /// After the screens (Honeydew change, #198): over the export's busy screen, how far it is and its pass, and an
    /// abort X that stops it. What it wrote stays (a split export's stems so far).
    pub(super) fn export_progress(&mut self, ctx: &egui::Context, m: &Metrics) {
        let Some(job) = &self.export else {
            return;
        };
        let progress = job.progress();
        let percent = (progress.done * 100.0).floor();
        let caption = format!("Pass {} of 2 · {percent} %", progress.pass);
        let cx = UiCtx {
            theme: &self.theme,
            m,
        };
        if views::busy_progress(ctx, &cx, job.title(), progress.done, &caption) {
            self.export_over(ctx);
        }
    }
}
