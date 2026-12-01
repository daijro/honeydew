//! Exports: the Save dialog's ZIP, MIDI and audio formats, and PROJECT `Quick Render`.
//!
//! - **Where.** `<user>/<folder>/<name>.<ext>`, the folder per format ([`ExportFormat::folder`]): `My Songs` for ZIP,
//!   `My MIDI` for MIDI, `My Tracks` for audio. A file that exists asks `The file already exists` first: `Replace
//!   files` writes over it, `Keep both` writes `name (n)` beside it, `Cancel` writes nothing and leaves the dialog open.
//!   The web downloads instead; its provider cannot see the downloads folder, so it never asks.
//! - **ZIP** holds `<name>.flm`, the song as a save writes it, and every user file (`@L@`) the song plays, at its path
//!   in the user folder; bundled files never. Nor, ever, a file that really is in the Original Content folder
//!   (imported content never leaves the user folder): `@R@`, an `@L@` path into it, or the
//!   `@L@Online Content` fallback into it. The song keeps their paths, for the recipient's own copy, and the flash
//!   says how many were left out. **MIDI** is [`smf_with`] the whole song, with its note effects applied per `Apply note
//!   effects` ([`ProjectFiles::midi_note_effects`]). Both flash `Saved!`.
//! - **Audio.** [`ProjectFiles::take_export`] hands the export to the app, which runs it as a [`Job`] behind the busy
//!   screen, on a worker thread ([`Exporting`], #198; the web in slices), with a progress bar: `Rendering "<file>"` (pass 1, [`Render::step`], 1024-frame blocks), `Processing "<file>"`
//!   ([`Render::finish`]), then `Encoding "<file>"` (pass 2, [`Stream::step`]: the same audio rendered again and
//!   processed), 1024 frames per push into a streaming encoder: 16-bit
//!   [`WavWriter`] or 32-bit float WAV, 16- or 24-bit [`FlacEncoder`], 192 or 320 kbps [`Mp3Encoder`], Vorbis quality
//!   0.4 or 1.0 [`OggEncoder`], per `High quality`. Once written, the message `Render complete` / `Saved to: <path
//!   below the user folder>` shows, with `Open My Tracks` (SONGS on the render) and `OK` (#72: a flash
//!   was gone before Android users found the file). The web, which downloads, flashes the two lines.
//! - **Tags** (#139). With PROJECT's `Write tags on export` on (the default), each file carries [`tags`]: Vorbis
//!   comments in FLAC and Ogg, ID3v2.4 in MP3, a `LIST` `INFO` chunk in WAV. An FLP's stems never do.
//! - **Errors.** No audible frame: `The song has no sound`. A render that cannot be built, is too long or cannot be
//!   written: `An error occurred while rendering`. MIDI with no lane to write: `Error: no data to save`. ZIP: the
//!   export messages (`Failed to save project` for the song, `Failed to compress files`, `Failed to export
//!   archive` for the write). A failed MIDI write: `Failed to save file`.
//!
//! - **Stems** (`Split mixer tracks`): one file per channel with content ([`stems_of`]), each rendered with its
//!   channel soloed (the engine's own routing) into `<user>/My Tracks/<name> - Multitrack <ext>/`, stems only.
//!   A silent stem is skipped; with none left the song has no sound. The busy screen shows `Exporting channel %d: %s`
//!   (1-based among the stems) over the stem's stage title. `Enable master effects` off leaves the master's rack
//!   out of each stem ([`RenderSpec::master_effects`]); the mix always plays it. The overwrite question covers the
//!   folder. The web downloads one `<name> - Multitrack <ext>.zip` of the stems instead.
//!
//! the loading titles name the file with its extension (`Rendering "Song.wav"`). `Cancel` on the overwrite
//! question returns to the dialog, as the preset dialog's does. A user file the song names that cannot be read is
//! left out of the archive (the song reports it missing anyway). An archive larger than [`MAX_FILE_BYTES`] fails, as a
//! song save does: it could never be opened again. Stems: `Keep both` numbers the folder (`… - Multitrack wav (1)`);
//! `Replace files` writes over the files of the same names and leaves the folder's others; each stem goes through the
//! whole processing pass (remainder, trim, normalize) on its own; the web archive holds the stems at its root;
//! `Quick Render` renders the mix, since Split is no kept option (it resets whenever the dialog opens).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use eframe::egui;

use honeydew_audio::flac_writer::FlacEncoder;
use honeydew_audio::mp3_writer::Mp3Encoder;
use honeydew_audio::ogg_writer::OggEncoder;
use honeydew_audio::wav_writer::{HEADER_LEN, WavWriter, float32_wav, header, info_chunk};

use super::{
    FileEvent, MAX_FILE_BYTES, OVERWRITE, ProjectFiles, SAMPLES_FOLDER, SAVE_FAILED,
    SAVE_FILE_FAILED, SAVED, in_user_folder, stamped, stem, too_large,
};
use crate::APP_NAME;
use crate::flm::chunk::{ContentPath, ContentRoot};
use crate::render::{Render, RenderError, RenderSpec, Stream};
use crate::sample_cache::{self, SampleCache};
use crate::smf::smf_with;
use crate::song::{ChannelKind, LaneKind, Song};
use crate::ui::main_menu::library::{FORBIDDEN, check_folder_name};
use crate::ui::save_dialog::{ExportFormat, RenderPage};
use crate::ui::views::Answer;

/// The export messages.
pub const NO_SOUND: &str = "The song has no sound";
pub const RENDER_FAILED: &str = "An error occurred while rendering";
pub const NO_DATA: &str = "Error: no data to save";
pub const ARCHIVE_FAILED: &str = "Failed to export archive";
pub const COMPRESS_FAILED: &str = "Failed to compress files";
/// The message after an FLP export that did not carry everything over exactly; a line for each follows.
pub const FLP_NOTICES: &str = "Saved. These parts differ in the .flp:";
/// The message after an audio export, its tag and its button that shows the render in SONGS (#72).
pub const RENDER_COMPLETE: &str = "Render complete";
pub const RENDERED_TAG: &str = "project_files_rendered";
pub const OPEN_TRACKS: &str = "Open My Tracks";
/// The render rate when no audio output runs.
pub const NO_AUDIO_RATE: u32 = 44_100;
/// Frames a slice renders at least: the render's block.
const BLOCK: usize = 1024;
/// The export work one egui frame does.
#[cfg(not(test))]
const SLICE_MS: u64 = 25;
/// The blocks a slice runs in tests, which never read the clock.
#[cfg(test)]
const TEST_SLICE_BLOCKS: usize = 64;

/// An export that went ahead ([`ProjectFiles::take_export`]): the app closes the Save dialog, and renders an audio one
/// into `path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    pub format: ExportFormat,
    /// The file, or with [`Split::Folder`] the stems' folder.
    pub path: PathBuf,
    pub split: Split,
    /// `Send` (#72): the file, or the stems, are shared once written ([`super::FileProvider::share`]).
    pub send: bool,
}

/// `Split mixer tracks`: where the stems go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Split {
    /// Off: the mix, into the file.
    #[default]
    Off,
    /// One file per stem, into the folder `<name> - Multitrack <ext>`.
    Folder,
    /// The web: one archive of the stems, `<name> - Multitrack <ext>.zip`, downloaded.
    Zip,
    /// An FLP's `Include rendered audio`: a WAV stem per channel, kept for the project's archive ([`Done::Rendered`]).
    Flp,
}

/// A split export's stems being written ([`ProjectFiles::write_stem`]): their folder, every stem file (for `Send`), the
/// files whose writes have not finished, whether every stem is rendered, and whether a write failed. `Render complete`
/// flashes once all are done.
#[derive(Default)]
pub(super) struct StemWrites {
    folder: PathBuf,
    files: Vec<PathBuf>,
    send: bool,
    writing: Vec<PathBuf>,
    rendered: bool,
    failed: bool,
}

/// An export waiting for the overwrite question, with the bytes of a ZIP or MIDI one.
pub(super) struct Asked {
    export: Export,
    bytes: Option<Vec<u8>>,
}

/// The format `Quick Render` renders: the one stored as `lastAudioFileFormat` (`id`), else WAV (also for a format with
/// no encoder yet).
pub fn quick_render_format(id: u8) -> ExportFormat {
    ExportFormat::from_id(id)
        .filter(|f| f.is_audio() && f.available())
        .unwrap_or(ExportFormat::Wav)
}

/// The tags a render of `song` writes (#139), by their Vorbis comment fields: PROJECT's title (else the song's file
/// name), author, album, genre, year and comment, each when it has more than spaces, and the app as the encoder.
pub fn tags(song: &Song) -> Vec<(&'static str, String)> {
    let meta = &song.file.meta;
    let title = match meta.display_title.trim() {
        "" => &song.title,
        _ => &meta.display_title,
    };
    let encoder = format!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
    let fields = [
        ("TITLE", title),
        ("ARTIST", &meta.author),
        ("ALBUM", &meta.album),
        ("GENRE", &meta.genre),
        ("DATE", &meta.year),
        ("COMMENT", &meta.comment),
        ("ENCODER", &encoder),
    ];
    (fields.into_iter())
        .filter(|(_, value)| !value.trim().is_empty())
        .map(|(field, value)| (field, value.trim().to_owned()))
        .collect()
}

/// `Saved!`, and a line for the imported content files a project archive left out (`left_out`), in the import's
/// `Imported %d file%s` pattern.
fn saved(left_out: usize) -> String {
    let s = if left_out == 1 { "" } else { "s" };
    match left_out {
        0 => SAVED.into(),
        n => format!("{SAVED}\n{n} original content file{s} not included"),
    }
}

/// The message a failed write of `format` shows.
fn failure(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::Zip | ExportFormat::Flp => ARCHIVE_FAILED,
        ExportFormat::Midi => SAVE_FILE_FAILED,
        _ => RENDER_FAILED,
    }
}

impl ProjectFiles {
    /// The Save dialog's `SAVE` with ZIP or MIDI, or `Render` with an audio format, with the file name `name`. Checks
    /// the name as `SAVE` does (a bad one shows its message), then writes a ZIP or MIDI file, or hands an audio one to
    /// the app ([`Self::take_export`]), split into stems with `split` ([`Split`]); an FLP with `split` (`Include
    /// rendered audio`) has the app render its stems first ([`Split::Flp`]). A file or stem folder that exists asks
    /// first ([`super::OVERWRITE_TAG`]). FLM ([`Self::dialog_save`]) and the formats that are not
    /// [`ExportFormat::available`] do nothing.
    pub fn export(&mut self, song: &Song, format: ExportFormat, name: &str, split: bool) {
        self.export_only(song, format, name, split, None);
    }

    /// The track menu's `Save as MIDI`: [`Self::export`] of MIDI with the bytes
    /// of channel `channel` alone, on MIDI channel 1 (its drum lanes on 10).
    pub fn save_as_midi(&mut self, song: &Song, channel: usize, name: &str) {
        self.export_only(song, ExportFormat::Midi, name, false, Some(channel));
    }

    /// [`Self::export`], a MIDI file of channel `only` alone when it is `Some`.
    fn export_only(
        &mut self,
        song: &Song,
        format: ExportFormat,
        name: &str,
        split: bool,
        only: Option<usize>,
    ) {
        let send = std::mem::take(&mut self.send);
        if format == ExportFormat::Flm || !format.available() {
            return;
        }
        let Some(name) = self.typed_name(name, format.ext()) else {
            return;
        };
        let Some(user) = self.user.clone() else {
            return self.fail(failure(format), "There is no user folder.".into());
        };
        self.export_left_out = 0;
        let bytes = match format {
            ExportFormat::Zip => match self.archive(song, &name) {
                Ok((bytes, left_out)) => {
                    self.export_left_out = left_out;
                    Some(bytes)
                }
                Err((title, detail)) => return self.fail(title, detail),
            },
            // Rendered first ([`Split::Flp`]), then archived.
            ExportFormat::Flp if split => None,
            ExportFormat::Flp => match self.flp_archive(song, &name, &[]) {
                Ok(bytes) => Some(bytes),
                Err(err) => return self.fail(COMPRESS_FAILED, err),
            },
            ExportFormat::Midi => match smf_with(song, only, self.midi_note_effects) {
                Ok(bytes) => Some(bytes),
                Err(_) => {
                    self.message = Some(vec![NO_DATA.into()]);
                    return;
                }
            },
            _ => None,
        };
        let ext = format.ext();
        let (file, split) = match (split, format.is_audio(), self.provider.folders()) {
            (true, false, _) if format == ExportFormat::Flp => {
                (format!("{name}.{ext}"), Split::Flp)
            }
            (true, true, true) => (format!("{name} - Multitrack {ext}"), Split::Folder),
            (true, true, false) => (format!("{name} - Multitrack {ext}.zip"), Split::Zip),
            _ => (format!("{name}.{ext}"), Split::Off),
        };
        let path = user.join(format.folder()).join(&file);
        let export = Export {
            format,
            path,
            split,
            send,
        };
        if self.provider.exists(&export.path) {
            self.message = Some(vec![OVERWRITE.into(), file]);
            self.overwrite = Some(name);
            self.export_asked = Some(Asked { export, bytes });
            return;
        }
        self.go(export, bytes);
    }

    /// PROJECT `Quick Render`: [`Self::export`] of `format`, named as the Save dialog would propose, with no dialog: the
    /// mix, never split.
    pub fn quick_render(&mut self, song: &Song, format: ExportFormat) {
        let name = self.proposed_name(song);
        self.export(song, format, &name, false);
    }

    /// The overwrite question for `asked` was answered: `Replace files` writes over the file, `Keep both` writes the
    /// first free `name (n)` beside it (a stem folder's whole name, which may hold dots, takes the ` (n)`), `Cancel`
    /// nothing.
    pub(super) fn export_answered(&mut self, mut asked: Asked, answer: Answer) {
        match answer {
            Answer::Extra => {}
            Answer::Yes if asked.export.split == Split::Folder => {
                let path = &asked.export.path;
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let free = (1..)
                    .map(|n| path.with_file_name(format!("{name} ({n})")))
                    .find(|p| !self.taken(p))
                    .expect("an unbounded range has a free number");
                asked.export.path = free;
            }
            Answer::Yes => {
                let (path, ext) = (&asked.export.path, asked.export.format.ext());
                let name = self.free_name(path.parent(), &stem(path), ext, None);
                asked.export.path = path.with_file_name(format!("{name}.{ext}"));
            }
            Answer::No => return,
        }
        self.go(asked.export, asked.bytes);
    }

    /// The export goes ahead: a ZIP or MIDI one is written now.
    fn go(&mut self, export: Export, bytes: Option<Vec<u8>>) {
        if let Some(bytes) = bytes {
            self.write_export(&export, bytes);
        }
        self.stem_writes = StemWrites::default();
        self.exported = Some(export);
    }

    /// The export that went ahead since the last call, for the app: it closes the Save dialog and renders an audio one.
    pub fn take_export(&mut self) -> Option<Export> {
        self.exported.take()
    }

    /// Writes `export`'s file (the web downloads it). Once written, `Saved!` flashes, or `Render complete\nSaved to:
    /// <path>` for audio; a failed write shows its format's message.
    pub fn write_export(&mut self, export: &Export, bytes: Vec<u8>) {
        self.export_saving = Some(export.clone());
        self.provider.save(&export.path, false, bytes);
    }

    /// Writes the stem file `name` of the split export `export` into its folder. Once every stem is rendered
    /// ([`Self::stems_rendered`]) and written, `Render complete\nSaved to: <folder>` flashes; a failed write shows its
    /// message instead.
    pub fn write_stem(&mut self, export: &Export, name: &str, bytes: Vec<u8>) {
        let path = export.path.join(name);
        self.stem_writes.folder.clone_from(&export.path);
        self.stem_writes.send = export.send;
        self.stem_writes.files.push(path.clone());
        self.stem_writes.writing.push(path.clone());
        self.provider.save(&path, false, bytes);
    }

    /// A stem of the split export under way could not be written: the app ends the export (its message shows).
    pub fn stem_write_failed(&self) -> bool {
        self.stem_writes.failed
    }

    /// Every stem of the split export under way is rendered ([`Done::Stems`]).
    pub fn stems_rendered(&mut self) {
        self.stem_writes.rendered = true;
        self.stems_flash();
    }

    /// `Render complete` for the stems' folder, once they are all rendered and written, unless a write failed.
    fn stems_flash(&mut self) {
        let writes = &mut self.stem_writes;
        if writes.rendered && writes.writing.is_empty() {
            writes.rendered = false;
            if !std::mem::take(&mut writes.failed) {
                let folder = writes.folder.clone();
                let stems = writes.send.then(|| std::mem::take(&mut writes.files));
                self.render_complete(folder);
                if let Some(stems) = stems {
                    self.share(&stems);
                }
            }
        }
    }

    /// `Render complete` and where `path` (the file, or the stems' folder) is, below the user folder. Where saves keep
    /// their folders it is a message whose `Open My Tracks` shows the render in SONGS ([`Self::take_open_tracks`], #72),
    /// else (the web's download) the flash.
    fn render_complete(&mut self, path: PathBuf) {
        let user = self.user.as_deref().unwrap_or(Path::new(""));
        let shown = path
            .strip_prefix(user)
            .unwrap_or(&path)
            .display()
            .to_string();
        let lines = vec![RENDER_COMPLETE.to_owned(), format!("Saved to: {shown}")];
        if self.provider.folders() {
            self.message = Some(lines);
            self.rendered = Some(path);
        } else {
            self.flash = Some(lines.join("\n"));
        }
    }

    /// The render the user asked to see with the render message's `Open My Tracks`, once: the app shows it in SONGS.
    pub fn take_open_tracks(&mut self) -> Option<PathBuf> {
        self.open_tracks.take()
    }

    /// A render failed: `The song has no sound` with no audible frame, else `An error occurred while rendering`.
    pub fn render_failed(&mut self, error: &RenderError) {
        let line = match error {
            RenderError::Silent => NO_SOUND,
            _ => RENDER_FAILED,
        };
        self.message = Some(vec![line.into()]);
    }

    /// `event` finishes the export write under way, or a stem's.
    pub(super) fn is_export_event(&self, event: &FileEvent) -> bool {
        (self.export_saving.as_ref()).is_some_and(|e| self.finishes(&e.path, event))
            || (self.stem_writes.writing.iter()).any(|path| self.finishes(path, event))
    }

    /// The export write under way finished with `event`: the flash, or the message.
    pub(super) fn export_done(&mut self, event: FileEvent) {
        let writing = &self.stem_writes.writing;
        if let Some(at) = writing.iter().position(|path| self.finishes(path, &event)) {
            self.stem_writes.writing.remove(at);
            if let FileEvent::Failed(_, detail) = event
                && !std::mem::replace(&mut self.stem_writes.failed, true)
            {
                self.fail(RENDER_FAILED, detail);
            }
            return self.stems_flash();
        }
        let Some(export) = self.export_saving.take() else {
            return;
        };
        if let (FileEvent::Saved(path), true) = (&event, export.send) {
            self.share(std::slice::from_ref(path));
        }
        match event {
            FileEvent::Saved(path) if export.format.is_audio() => self.render_complete(path),
            FileEvent::Saved(_) => {
                self.flash = Some(saved(std::mem::take(&mut self.export_left_out)));
                // What the FLP had no counterpart for.
                let notices = std::mem::take(&mut self.export_notices);
                if !notices.is_empty() {
                    let mut notices = notices;
                    super::cap_notices(&mut notices);
                    self.message = Some(
                        std::iter::once(FLP_NOTICES.to_owned())
                            .chain(notices)
                            .collect(),
                    );
                }
            }
            FileEvent::Failed(_, detail) => self.fail(failure(export.format), detail),
            FileEvent::Opened(..)
            | FileEvent::Picked(_)
            | FileEvent::Located(_)
            | FileEvent::Folder(_)
            | FileEvent::Copied(_)
            | FileEvent::SaveCancelled(_) => {}
        }
    }

    /// The project archive of `song` as `<name>.flm`: the song as a save writes it, then every user file it plays;
    /// and the count of original content files left out. An error carries its message's title.
    fn archive(&self, song: &Song, name: &str) -> Result<(Vec<u8>, usize), (&'static str, String)> {
        let mut song = stamped(song, name.to_owned());
        let (user_files, left_out) = self.user_files_of(&mut song);
        let flm = (self.codec.write)(&song).map_err(|e| (SAVE_FAILED, e))?;
        let mut entries = vec![(format!("{name}.flm"), flm)];
        entries.extend(user_files);
        let bytes = crate::zip::write(&entries).map_err(|e| (COMPRESS_FAILED, e.to_string()))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err((ARCHIVE_FAILED, too_large()));
        }
        Ok((bytes, left_out))
    }

    /// The user files `song` plays, by their `/` path in the user folder: what the sample cache asks to read for it.
    /// Only a DW program (`.dwp`) and an SFZ (`.sfz`, and the `.sfzh` it includes) are handed on, for the files they
    /// name; nothing else is decoded, parsed or stretched.
    /// A file it plays that really is in the Original Content folder, every link followed, is only counted.
    /// Issue #168: also each file a built-in Lemon plugin opens by its path, which its state then names by its path in
    /// the archive, for opening it to lead to the extracted file ([`Self::relink_plugin_files`]): a user file's path in
    /// the user folder, any other's [`Self::outside_name`].
    /// Honeydew change (#144): a sample from a library folder, which a song names by its own path, goes in by its
    /// [`Self::outside_name`] too, the song relinked to that file in the user folder.
    fn user_files_of(&self, song: &mut Song) -> (BTreeMap<String, Vec<u8>>, usize) {
        let (read, found) = (sample_cache::reader(self), RefCell::new(BTreeMap::new()));
        let left_out = RefCell::new(std::collections::BTreeSet::new());
        let library = RefCell::new(Vec::new());
        let record = |path: &ContentPath| {
            let bytes = read(path)?;
            let file = self.resolve(path);
            if let Some(file) = file.clone().filter(|file| self.in_content(file)) {
                left_out.borrow_mut().insert(file);
            } else if let Some(relative) = in_user_folder(path) {
                let parts: Vec<_> = relative.iter().map(|p| p.to_string_lossy()).collect();
                found.borrow_mut().insert(parts.join("/"), bytes.clone());
            } else if let (ContentPath::Plain(_), Some(file)) = (path, file) {
                library
                    .borrow_mut()
                    .push((path.clone(), file, bytes.clone()));
            }
            let (ContentPath::Shorthand { relative, .. } | ContentPath::Plain(relative)) = path;
            let ext = Path::new(relative).extension();
            let named = ["dwp", "sfz", "sfzh"];
            (ext.is_some_and(|e| named.iter().any(|x| e.eq_ignore_ascii_case(x)))).then_some(bytes)
        };
        SampleCache::default().load(song, &record);
        let (mut found, mut left_out) = (found.into_inner(), left_out.into_inner());
        let mut packed = std::collections::HashMap::new();
        for (path, file, bytes) in library.into_inner() {
            let name = self.outside_name(&found, &file, &bytes);
            found.insert(name.clone(), bytes);
            let (root, relative) = (ContentRoot::User, name);
            packed.insert(path, ContentPath::Shorthand { root, relative });
        }
        super::archive::relink(song, &|path| packed.get(path).cloned());
        crate::plugins::files::relink(song, &mut |path| {
            let file = Path::new(path);
            // A path on this disk is absolute; the web's copies have no root.
            if !(self.copies || file.is_absolute()) {
                return None;
            }
            let relative = match self.user_shorthand(file) {
                Some(ContentPath::Shorthand { relative, .. }) => Some(relative),
                _ => None,
            };
            let relative = relative.filter(|r| Self::stays_inside(Path::new(r)));
            let Ok(bytes) = self.read_user_file(file) else {
                return relative;
            };
            if self.in_content(file) {
                left_out.insert(file.to_owned());
                return relative;
            }
            let name = relative.unwrap_or_else(|| self.outside_name(&found, file, &bytes));
            found.insert(name.clone(), bytes);
            Some(name)
        });
        (found, left_out.len())
    }

    /// The archive name of the file `file` from outside the user folder, of `bytes` (issue #168): `My Samples/<its
    /// name>`, numbered ` (2)` and up while the archive has other bytes of that name or the user folder a file of it.
    fn outside_name(&self, found: &BTreeMap<String, Vec<u8>>, file: &Path, bytes: &[u8]) -> String {
        let stem = file
            .file_stem()
            .unwrap_or("Sample".as_ref())
            .to_string_lossy();
        let ext = (file.extension()).map_or(String::new(), |e| format!(".{}", e.to_string_lossy()));
        let user = self.user.clone().unwrap_or_default();
        let taken = |name: &str| {
            let name = format!("{name}{ext}");
            (found.get(&name))
                .map_or_else(|| self.user_file_exists(&user.join(&name)), |b| b != bytes)
        };
        let name = crate::token_map::free(&format!("{SAMPLES_FOLDER}/{stem}"), taken);
        format!("{name}{ext}")
    }
}

/// An audio export under way: the render's pass 1, the start of pass 2, then pass 2 into the encoder, in slices
/// ([`Job::step`]); with [`Split`] on, so for each stem in turn.
pub struct Job {
    export: Export,
    rate: u32,
    high_quality: bool,
    stage: Stage,
    /// A split export's stems.
    split: Option<Box<Stems>>,
    /// What each file is tagged with ([`Self::with_tags`]).
    tags: Vec<(&'static str, String)>,
}

/// What a [`Job::step`] ended with.
#[derive(Debug)]
pub enum Done {
    /// The file: the mix, or the web's archive of the stems. The job is over.
    File(Vec<u8>),
    /// A stem for the folder ([`Split::Folder`]): its file name and bytes. More may follow.
    Stem(String, Vec<u8>),
    /// Every stem is rendered, at least one handed over. The job is over.
    Stems,
    /// An FLP's stems ([`Split::Flp`]): the song they are of, and each a WAV file by its channel there, for
    /// [`ProjectFiles::flp_rendered`]. The job is over.
    Rendered(Box<Song>, Vec<(usize, Vec<u8>)>),
    /// The job is over: `Silent` also when no stem has sound.
    Failed(RenderError),
}

/// A split export's stems: what each renders from, each one's channel and file name ([`stems_of`]), the one under way,
/// how many have sound, and on the web those, for the archive.
struct Stems {
    song: Song,
    samples: SampleCache,
    spec: RenderSpec,
    stems: Vec<(usize, String)>,
    at: usize,
    written: usize,
    zip: Vec<(String, Vec<u8>)>,
}

enum Stage {
    Rendering(Box<Render>),
    Processing(Box<Render>),
    Encoding {
        stream: Box<Stream>,
        encoder: Encoder,
    },
    Done,
}

impl Job {
    /// Starts rendering `export` of `song`, with `samples` loaded for it, at `rate` Hz with the options of `page`: the
    /// mix, or with [`Split`] the first stem (`Silent` when no channel has content). An FLP's stems are the whole song
    /// and its remainder in 32-bit float, without the master's effects (the project's master has them).
    pub fn new(
        song: &Song,
        samples: &SampleCache,
        export: Export,
        page: RenderPage,
        rate: u32,
    ) -> Result<Self, RenderError> {
        let page = match export.split {
            Split::Flp => RenderPage {
                high_quality: true,
                ..RenderPage::default()
            },
            _ => page,
        };
        let mut spec = RenderSpec {
            range: page.range,
            remainder: page.remainder,
            normalize: page.normalize,
            high_quality: page.high_quality,
            rate,
            solo: None,
            master_effects: export.split == Split::Off || page.master_effects,
        };
        let mut split = None;
        if export.split != Split::Off {
            let ext = match export.split {
                Split::Flp => "wav",
                _ => export.format.ext(),
            };
            let stems = stems_of(song, ext);
            spec.solo = Some(stems.first().ok_or(RenderError::Silent)?.0);
            split = Some(Box::new(Stems {
                song: song.clone(),
                samples: samples.clone(),
                spec,
                stems,
                at: 0,
                written: 0,
                zip: Vec::new(),
            }));
        }
        let render = Render::new(song, samples, spec)?;
        Ok(Self {
            export,
            rate,
            high_quality: page.high_quality,
            stage: Stage::Rendering(Box::new(render)),
            split,
            tags: Vec::new(),
        })
    }

    /// The job tags each file it writes with `tags` ([`tags`]), but an FLP's stems: `flp::export` reads their plain
    /// 46-byte WAV header.
    pub fn with_tags(mut self, tags: Vec<(&'static str, String)>) -> Self {
        if self.export.split != Split::Flp {
            self.tags = tags;
        }
        self
    }

    pub fn export(&self) -> &Export {
        &self.export
    }

    /// The busy screen's title for the stage the next [`Self::step`] runs: `Rendering "<file>"`, `Processing
    /// "<file>"` or `Encoding "<file>"`, under `Exporting channel <n>: <channel name>` for a stem.
    pub fn title(&self) -> String {
        let next = (self.split.as_ref()).is_some_and(|split| split.at < split.stems.len());
        let stage = match self.stage {
            // Between stems: the next one renders next.
            Stage::Done if next => "Rendering",
            Stage::Rendering(_) => "Rendering",
            Stage::Processing(_) => "Processing",
            Stage::Encoding { .. } | Stage::Done => "Encoding",
        };
        let Some(split) = &self.split else {
            let file = self.export.path.file_name().unwrap_or_default();
            return format!("{stage} \"{}\"", file.to_string_lossy());
        };
        let at = split.at.min(split.stems.len() - 1);
        let (channel, file) = &split.stems[at];
        let name = &split.song.channels[*channel].name;
        format!("Exporting channel {}: {name}\n{stage} \"{file}\"", at + 1)
    }

    /// One slice of the stage under way, a block at a time until `over` says the slice is spent (at least one block).
    /// The end of a stage ends the slice, so the busy screen shows the next stage's title before it runs. Returns what
    /// the job ended with, or a stem to write.
    pub fn step(&mut self, over: &mut dyn FnMut() -> bool) -> Option<Done> {
        loop {
            match std::mem::replace(&mut self.stage, Stage::Done) {
                Stage::Rendering(mut render) => {
                    if render.step(BLOCK) {
                        self.stage = Stage::Processing(render);
                        return None;
                    }
                    self.stage = Stage::Rendering(render);
                }
                Stage::Processing(render) => {
                    let stream = match render.finish() {
                        Ok(stream) => stream,
                        Err(RenderError::Silent) if self.split.is_some() => {
                            return self.next_stem(None);
                        }
                        Err(error) => return Some(Done::Failed(error)),
                    };
                    let frames = stream.frames();
                    let tags: Vec<_> = (self.tags.iter()).map(|(f, v)| (*f, v.as_str())).collect();
                    let (format, rate, hq) = (self.export.format, self.rate, self.high_quality);
                    let encoder = Encoder::new(format, rate, hq, frames, &tags);
                    self.stage = Stage::Encoding {
                        stream: Box::new(stream),
                        encoder,
                    };
                    return None;
                }
                Stage::Encoding {
                    mut stream,
                    mut encoder,
                } => {
                    // The step after the last block ends the file, and drops the stream's engine where the job was
                    // made ([`Self::runs_anywhere`]).
                    if stream.done() {
                        let bytes = encoder.finish();
                        return match self.split {
                            None => Some(Done::File(bytes)),
                            Some(_) => self.next_stem(Some(bytes)),
                        };
                    }
                    // Pass 2: a block rendered, and pushed once a whole one is there.
                    if let Some([left, right]) = stream.step() {
                        encoder.push(left, right);
                    }
                    let ended = stream.done();
                    self.stage = Stage::Encoding { stream, encoder };
                    if ended {
                        return None;
                    }
                }
                Stage::Done => {
                    let split = self.split.as_mut()?;
                    // The next stem starts rendering.
                    if let Some(&(channel, _)) = split.stems.get(split.at) {
                        let spec = RenderSpec {
                            solo: Some(channel),
                            ..split.spec
                        };
                        let render = match Render::new(&split.song, &split.samples, spec) {
                            Ok(render) => render,
                            Err(error) => return Some(Done::Failed(error)),
                        };
                        self.stage = Stage::Rendering(Box::new(render));
                        continue;
                    }
                    return Some(match (split.written, self.export.split) {
                        (0, _) => Done::Failed(RenderError::Silent),
                        // ponytail: deflated in one go, a stall for long stems; in slices if the web's UI stalls.
                        (_, Split::Zip) => match crate::zip::write(&std::mem::take(&mut split.zip))
                        {
                            Ok(zip) => Done::File(zip),
                            // Past zip's 4 GiB, which wasm32 memory never holds anyway.
                            Err(_) => Done::Failed(RenderError::Archive),
                        },
                        (_, Split::Flp) => {
                            let channel = |file: &str| split.stems.iter().find(|s| s.1 == file);
                            let zip = std::mem::take(&mut split.zip).into_iter();
                            let stems =
                                zip.filter_map(|(file, wav)| Some((channel(&file)?.0, wav)));
                            let stems = stems.collect();
                            Done::Rendered(Box::new(std::mem::take(&mut split.song)), stems)
                        }
                        _ => Done::Stems,
                    });
                }
            }
            if over() {
                return None;
            }
        }
    }

    /// Whether the next [`Self::step`] may run on another thread than the one that made the job (#198): it renders pass
    /// 1 or pass 2. Building or dropping an engine (plugins are hosted on the app's thread, [`crate::plugins`]), and
    /// what ends a file or a stem, run there.
    pub fn runs_anywhere(&self) -> bool {
        match &self.stage {
            Stage::Rendering(_) => true,
            Stage::Encoding { stream, .. } => !stream.done(),
            Stage::Processing(_) | Stage::Done => false,
        }
    }

    /// How far the job is (#198): pass 1 is the first half of each file, pass 2 the second, and a split export's
    /// stems share the whole.
    pub fn progress(&self) -> Progress {
        let split = self.split.as_deref();
        let next = split.is_some_and(|split| split.at < split.stems.len());
        let (pass, part) = match &self.stage {
            Stage::Rendering(render) => (1, render.progress() / 2.0),
            Stage::Processing(_) => (1, 0.5),
            Stage::Encoding { stream, .. } => (2, 0.5 + stream.progress() / 2.0),
            // Between stems: the next one renders next.
            Stage::Done if next => (1, 0.0),
            Stage::Done => (2, 1.0),
        };
        let done = match split {
            Some(split) => (split.at as f32 + part) / split.stems.len() as f32,
            None => part,
        };
        Progress {
            pass,
            done: done.min(1.0),
        }
    }

    /// The stem under way is done with `bytes` (`None`: it had no sound, and is skipped). A stem for the folder is
    /// handed over (the web keeps it for the archive) before the next one is built, at the next step, which also ends
    /// the job after the last.
    fn next_stem(&mut self, bytes: Option<Vec<u8>>) -> Option<Done> {
        let split = self.split.as_mut()?;
        let file = split.stems[split.at].1.clone();
        split.at += 1;
        let bytes = bytes?;
        split.written += 1;
        if matches!(self.export.split, Split::Zip | Split::Flp) {
            split.zip.push((file, bytes));
            return None;
        }
        Some(Done::Stem(file, bytes))
    }
}

/// How far an export is ([`Job::progress`]): the pass under way, 1 or 2, and the whole export's share done, 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Progress {
    pub pass: u8,
    pub done: f32,
}

/// Worker threads run exports, but on the web, which has none.
const THREADS: bool = cfg!(not(target_arch = "wasm32"));
/// How often a worker's progress is drawn.
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

/// An audio export under way in the app (Honeydew change, #198): its [`Job`] renders and encodes on a worker thread,
/// flat out while the UI stays responsive, and comes back to the app's thread for the steps that must run there
/// ([`Job::runs_anywhere`]). The web runs it all on its one thread, in slices.
pub struct Exporting {
    /// The job while it is here.
    job: Option<Job>,
    worker: Option<Worker>,
    export: Export,
    title: String,
    progress: Progress,
}

/// What a worker sends: its progress after each slice, then the job back with what its last step ended with.
enum Sent {
    Progress(Progress),
    Back(Box<Job>, Option<Done>),
}

/// A job away on its worker thread. Dropping it stops the worker and takes the job back first, so that its engines go
/// here too.
struct Worker {
    sent: mpsc::Receiver<Sent>,
    stop: Arc<AtomicBool>,
}

impl Worker {
    /// `job` runs on a thread of its own, in slices, until it ends, needs the app's thread or is stopped. `ctx` draws
    /// its progress.
    fn spawn(mut job: Job, ctx: egui::Context) -> Self {
        let (tx, sent) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        std::thread::spawn(move || {
            let done = loop {
                let done = job.step(&mut slice());
                if done.is_some() || !job.runs_anywhere() || stopped.load(Ordering::Relaxed) {
                    break done;
                }
                // The receiver waits for the job ([`Worker::drop`]), so every send arrives.
                let _ = tx.send(Sent::Progress(job.progress()));
                ctx.request_repaint_after(PROGRESS_EVERY);
            };
            let _ = tx.send(Sent::Back(Box::new(job), done));
            ctx.request_repaint();
        });
        Self { sent, stop }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Within a slice the job comes back, and is dropped here; a panic there ends the channel.
        while let Ok(sent) = self.sent.recv() {
            if matches!(sent, Sent::Back(..)) {
                break;
            }
        }
    }
}

impl Exporting {
    pub fn new(job: Job) -> Self {
        Self {
            export: job.export().clone(),
            title: job.title(),
            progress: job.progress(),
            job: Some(job),
            worker: None,
        }
    }

    pub fn export(&self) -> &Export {
        &self.export
    }

    /// The busy screen's title ([`Job::title`]), and how far the job is.
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn progress(&self) -> Progress {
        self.progress
    }

    /// The job is on its worker, which asks `ctx` for the frames that show its progress.
    pub fn away(&self) -> bool {
        self.worker.is_some()
    }

    /// The frame's turn: what the worker sent, or the job sent away where it can go, else a step of it here (on the
    /// web a slice). What the job ended with, or a stem to write, as [`Job::step`].
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<Done> {
        if let Some(worker) = &self.worker {
            loop {
                match worker.sent.try_recv() {
                    Ok(Sent::Progress(progress)) => self.progress = progress,
                    Ok(Sent::Back(job, done)) => {
                        (self.title, self.progress) = (job.title(), job.progress());
                        (self.job, self.worker) = (Some(*job), None);
                        return done;
                    }
                    Err(mpsc::TryRecvError::Empty) => return None,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.worker = None;
                        return Some(Done::Failed(RenderError::Stopped));
                    }
                }
            }
        }
        let job = self.job.as_mut()?;
        if THREADS && job.runs_anywhere() {
            let job = self.job.take()?;
            self.worker = Some(Worker::spawn(job, ctx.clone()));
            return None;
        }
        let done = match THREADS {
            // Only what must run here: a block at most.
            true => job.step(&mut || true),
            false => job.step(&mut slice()),
        };
        (self.title, self.progress) = (job.title(), job.progress());
        done
    }
}

/// The stems of `song`: each channel but the master and the sends that has content (a clip with an event, or an
/// audio clip), with its file `<channel name>.<ext>`. In the name, `/\:*?"<>|`
/// and control characters are `_`, a name no file can have (empty, hidden, a device name) takes a `_` first, and a
/// name taken (in any case: some desktops ignore it) takes ` 1`, ` 2`, ….
fn stems_of(song: &Song, ext: &str) -> Vec<(usize, String)> {
    let mut taken: Vec<String> = Vec::new();
    let channels = song.channels.iter().enumerate();
    channels
        .filter(|(_, c)| !matches!(c.kind, ChannelKind::Master | ChannelKind::EffectTrack))
        .filter(|(_, c)| {
            (c.lanes.iter()).any(|l| {
                (l.clips.iter()).any(|clip| l.kind == LaneKind::Audio || !clip.events.is_empty())
            })
        })
        .map(|(channel, c)| {
            let bad = |ch: char| FORBIDDEN.contains(ch) || ch.is_control();
            let mut base: String = c
                .name
                .chars()
                .map(|ch| if bad(ch) { '_' } else { ch })
                .collect();
            if check_folder_name(&format!("{base}.{ext}")).is_err() {
                base.insert(0, '_');
            }
            let name = std::iter::once(base.clone())
                .chain((1..).map(|n| format!("{base} {n}")))
                .find(|name| !taken.contains(&name.to_lowercase()))
                .expect("an unbounded range has a free number");
            taken.push(name.to_lowercase());
            (channel, format!("{name}.{ext}"))
        })
        .collect()
}

/// Whether the slice of export work begun now is spent: [`SLICE_MS`] of wall time.
#[cfg(not(any(test, target_arch = "wasm32")))]
pub fn slice() -> impl FnMut() -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_millis(SLICE_MS);
    move || std::time::Instant::now() >= end
}

/// [`slice`] on the web, where std's clock panics: `Date.now()`.
#[cfg(all(not(test), target_arch = "wasm32"))]
pub fn slice() -> impl FnMut() -> bool {
    let end = web_sys::js_sys::Date::now() + SLICE_MS as f64;
    move || web_sys::js_sys::Date::now() >= end
}

/// [`slice`] in tests: spent after [`TEST_SLICE_BLOCKS`] blocks, whatever the clock says.
#[cfg(test)]
pub fn slice() -> impl FnMut() -> bool {
    let mut blocks = 0;
    move || {
        blocks += 1;
        blocks >= TEST_SLICE_BLOCKS
    }
}

/// A streaming stereo encoder (`High quality` picks its settings).
// ponytail: the encoded file is held whole (float WAV 8 B/frame ≈ 690 MB for 30 min at 48 kHz; wasm memory never
// shrinks); a sink (native temp file + rename, web Blob parts) if that bites.
enum Encoder {
    /// 16-bit PCM WAV.
    Pcm16(WavWriter<Cursor<Vec<u8>>>),
    /// 32-bit float WAV: the whole file's header, then the frames as they come.
    Float(Vec<u8>),
    Flac(FlacEncoder),
    /// Boxed: rusty_mp3's state is kilobytes.
    Mp3(Box<Mp3Encoder>),
    /// Boxed: libvorbis's analysis state is kilobytes too.
    Ogg(Box<OggEncoder>),
}

impl Encoder {
    /// For `frames` frames of `format` at `rate` Hz, tagged with `tags`. WAV is also the encoder of a format that has
    /// none yet (no such format is available to export).
    fn new(
        format: ExportFormat,
        rate: u32,
        high_quality: bool,
        frames: usize,
        tags: &[(&str, &str)],
    ) -> Self {
        match (format, high_quality) {
            (ExportFormat::Flac, hq) => {
                let bits = if hq { 24 } else { 16 };
                Self::Flac(FlacEncoder::with_tags(rate, bits, 2, tags))
            }
            (ExportFormat::Mp3, hq) => Self::Mp3(Box::new(Mp3Encoder::with_tags(rate, hq, tags))),
            (ExportFormat::Ogg, hq) => Self::Ogg(Box::new(OggEncoder::with_tags(rate, hq, tags))),
            (_, false) => {
                let out = Cursor::new(Vec::with_capacity(HEADER_LEN + frames * 4));
                let wav = WavWriter::with_tags(out, rate, 2, tags);
                Self::Pcm16(wav.expect("a Vec takes every write"))
            }
            (_, true) => {
                // `float32_wav`'s header, its sizes those of `frames` frames (capped as its own are).
                let mut out = header(3, 2, rate, 32, frames as u64 * 8, &info_chunk(tags));
                out.reserve(frames * 8);
                Self::Float(out)
            }
        }
    }

    fn push(&mut self, left: &[f32], right: &[f32]) {
        match self {
            Self::Pcm16(wav) => {
                let frames: Vec<f32> = (left.iter().zip(right))
                    .flat_map(|(&l, &r)| [l, r])
                    .collect();
                wav.write(&frames).expect("a Vec takes every write");
            }
            Self::Float(out) => {
                out.extend_from_slice(&float32_wav(0, &[left, right])[HEADER_LEN..])
            }
            Self::Flac(flac) => flac.push(&[left, right]),
            Self::Mp3(mp3) => mp3.push(&[left, right]),
            Self::Ogg(ogg) => ogg.push(&[left, right]),
        }
    }

    fn finish(self) -> Vec<u8> {
        match self {
            Self::Pcm16(wav) => wav.finish().expect("a Vec takes every write").into_inner(),
            Self::Float(out) => out,
            Self::Flac(flac) => flac.finish(),
            Self::Mp3(mp3) => mp3.finish(),
            Self::Ogg(ogg) => ogg.finish(),
        }
    }
}

#[cfg(test)]
mod tests;
