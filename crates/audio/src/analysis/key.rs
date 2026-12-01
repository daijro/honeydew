//! A Honeydew addition (#162, #206): the key and scale of a sample, estimated on the app thread when asked
//! (never the audio thread) from its pitch-class profile:
//! - the channels' mean, in Hann windows of rate/3 frames rounded up to a power of two (2.7 Hz bins at 44.1 kHz),
//!   half overlapping, at most [`WINDOWS`] of them spread evenly over the frames;
//! - each window's spectral peaks (a bin above both neighbours and at least [`PEAK_FLOOR`] of the window's loudest)
//!   from C2 to B6 add their magnitude to their nearest semitone's pitch class;
//! - the profile's Pearson correlation with the Krumhansl–Kessler major and minor profiles turned to each of the 24
//!   tonics: the best is the key, its correlation the confidence. It is sure from [`SURE`], at least [`MARGIN`] above
//!   the next best (often the relative or parallel key), with its third at least [`THIRD`] of the strongest class (a
//!   bare fifth is major or minor alike).
// ponytail: one profile for the whole range, so a key change reads as a blend; and a lone pitched note reads as its
// root's major key, its harmonics being a major triad. A per-section estimate if users ask for either.

use std::f64::consts::TAU;
use std::ops::Range;

use crate::sample::SampleData;
use crate::slicer::fft;

/// Pitch-class names, C first.
pub const NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];
/// Krumhansl and Kessler's (1982) probe-tone ratings of the degrees of a major and a minor key, tonic first.
const MAJOR: [f64; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
const MINOR: [f64; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];
/// The notes the profile counts, MIDI: C2 … B6.
const NOTES: Range<f64> = 35.5..95.5;
/// At most this many windows.
// ponytail: a cap keeps a long song to ~0.1 s on the app thread; a worker if phones ever stall on it.
const WINDOWS: usize = 256;
/// A peak counts from this fraction of its window's loudest (−40 dB).
const PEAK_FLOOR: f64 = 0.01;
/// The correlation a sure key reaches, its lead over the next best, and its third's share of the strongest class.
const SURE: f64 = 0.7;
const MARGIN: f64 = 0.05;
const THIRD: f64 = 0.1;

/// A key: its tonic's pitch class (0 = C) and its scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub tonic: u8,
    pub minor: bool,
}

impl Key {
    /// "A minor", "C# major".
    pub fn name(self) -> String {
        let scale = if self.minor { "minor" } else { "major" };
        format!("{} {scale}", NAMES[usize::from(self.tonic % 12)])
    }
}

/// What [`detect`] found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Estimate {
    pub key: Key,
    /// The next best key.
    pub other: Key,
    /// How well the sample fits the key, 0 … 1.
    pub confidence: f32,
    /// The key stands out: confident enough, and clear of the next best.
    pub sure: bool,
}

/// The key of `sample`'s `frames` (clamped to its length); `None` for silence or no pitch.
pub fn detect(sample: &SampleData, frames: Range<usize>) -> Option<Estimate> {
    let profile = chroma(sample, frames);
    let mut keys: Vec<(f64, Key)> = (0..24)
        .map(|i| {
            let key = Key {
                tonic: (i % 12) as u8,
                minor: i >= 12,
            };
            let ratings = if key.minor { &MINOR } else { &MAJOR };
            let turned: [f64; 12] =
                std::array::from_fn(|pc| ratings[(pc + 12 - usize::from(key.tonic)) % 12]);
            (correlation(&profile, &turned), key)
        })
        .collect();
    keys.sort_by(|a, b| b.0.total_cmp(&a.0));
    let ((r, key), (next, other)) = (keys[0], keys[1]);
    let strongest = profile.iter().copied().fold(0.0, f64::max);
    let third = profile[(usize::from(key.tonic) + if key.minor { 3 } else { 4 }) % 12];
    // A flat profile (silence) has no correlation.
    r.is_finite().then(|| Estimate {
        key,
        other,
        confidence: r.max(0.0) as f32,
        sure: r >= SURE && r - next >= MARGIN && third >= THIRD * strongest,
    })
}

/// The pitch-class profile of `sample`'s `frames`, C first (module docs).
fn chroma(sample: &SampleData, frames: Range<usize>) -> [f64; 12] {
    let end = frames.end.min(sample.frames());
    let start = frames.start.min(end);
    let n = end - start;
    let size = (sample.sample_rate as usize / 3).next_power_of_two().max(4);
    let bin = f64::from(sample.sample_rate) / size as f64;
    let classes: Vec<(usize, usize)> = (1..size / 2)
        .filter_map(|k| {
            let note = 69.0 + 12.0 * (k as f64 * bin / 440.0).log2();
            NOTES
                .contains(&note)
                .then(|| (k, note.round() as usize % 12))
        })
        .collect();
    let hann: Vec<f64> = (0..size)
        .map(|i| 0.5 - 0.5 * (TAU * i as f64 / size as f64).cos())
        .collect();
    let mono = |f: usize| match &sample.right {
        Some(r) => 0.5 * (f64::from(sample.left[f]) + f64::from(r[f])),
        None => f64::from(sample.left[f]),
    };
    let windows = (n.saturating_sub(size) / (size / 2) + 1).min(WINDOWS);
    let (mut re, mut im, mut mag) = (vec![0.0; size], vec![0.0; size], vec![0.0; size / 2 + 1]);
    let mut profile = [0.0; 12];
    for w in 0..windows {
        let at = start
            + if windows > 1 {
                w * (n - size) / (windows - 1)
            } else {
                0
            };
        for i in 0..size {
            re[i] = if at + i < end {
                mono(at + i) * hann[i]
            } else {
                0.0
            };
            im[i] = 0.0;
        }
        fft(&mut re, &mut im);
        for (k, m) in mag.iter_mut().enumerate() {
            *m = re[k].hypot(im[k]);
        }
        let loudest = classes.iter().map(|&(k, _)| mag[k]).fold(0.0, f64::max);
        for &(k, pc) in &classes {
            if mag[k] > mag[k - 1] && mag[k] >= mag[k + 1] && mag[k] >= PEAK_FLOOR * loudest {
                profile[pc] += mag[k];
            }
        }
    }
    profile
}

/// Pearson's correlation of `x` and `y`; NaN when either is flat.
fn correlation(x: &[f64; 12], y: &[f64; 12]) -> f64 {
    let mean = |v: &[f64; 12]| v.iter().sum::<f64>() / 12.0;
    let (mx, my) = (mean(x), mean(y));
    let (mut xy, mut xx, mut yy) = (0.0, 0.0, 0.0);
    for (a, b) in x.iter().zip(y) {
        let (a, b) = (a - mx, b - my);
        (xy, xx, yy) = (xy + a * b, xx + a * a, yy + b * b);
    }
    xy / (xx * yy).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    /// Each of `chords` (MIDI notes) for `secs`, one after another: tones of four harmonics at 1/h, 44.1 kHz.
    fn play(chords: &[&[u8]], secs: f64) -> SampleData {
        let rate = 44_100;
        let n = (secs * f64::from(rate)) as usize;
        let left: Vec<f32> = (chords.iter())
            .flat_map(|notes| {
                (0..n).map(move |i| {
                    let t = i as f64 / f64::from(rate);
                    let fade = (t * 50.0).min((secs - t) * 50.0).min(1.0);
                    let tone = |k: u8| {
                        let f = 440.0 * ((f64::from(k) - 69.0) / 12.0).exp2();
                        (1..=4)
                            .map(|h| (TAU * f * f64::from(h) * t).sin() / f64::from(h))
                            .sum::<f64>()
                    };
                    (0.1 * fade * notes.iter().map(|&k| tone(k)).sum::<f64>()) as f32
                })
            })
            .collect();
        SampleData {
            sample_rate: rate,
            left: left.into(),
            right: None,
            meta: Default::default(),
        }
    }

    fn key(sample: &SampleData) -> Option<(String, bool)> {
        detect(sample, 0..sample.frames()).map(|e| (e.key.name(), e.sure))
    }

    #[test]
    fn chords_and_scales_read_in_their_keys_and_a_bare_fifth_or_silence_does_not() {
        let sure = |name: &str| Some((name.to_string(), true));
        // I IV V I in C, then i iv V i in A minor, a second each, roots in the bass.
        const C: [&[u8]; 4] = [
            &[48, 60, 64, 67],
            &[53, 65, 69, 72],
            &[55, 67, 71, 74],
            &[48, 60, 64, 67],
        ];
        const AM: [&[u8]; 4] = [
            &[45, 57, 60, 64],
            &[50, 62, 65, 69],
            &[52, 64, 68, 71],
            &[45, 57, 60, 64],
        ];
        assert_eq!(key(&play(&C, 1.0)), sure("C major"));
        assert_eq!(key(&play(&AM, 1.0)), sure("A minor"));
        // Only the frames asked for count.
        let both = play(&[C, AM].concat(), 1.0);
        let at = |e: Option<Estimate>| e.map(|e| e.key.name());
        assert_eq!(at(detect(&both, 0..176_400)).as_deref(), Some("C major"));
        assert_eq!(
            at(detect(&both, 176_400..usize::MAX)).as_deref(),
            Some("A minor")
        );
        // The scales, half a second a note, up from the tonic and back down.
        let scale = |up: [u8; 8]| {
            let notes: Vec<&[u8]> = (up.iter().chain(up.iter().rev().skip(1)))
                .map(std::slice::from_ref)
                .collect();
            play(&notes, 0.5)
        };
        assert_eq!(
            key(&scale([60, 62, 64, 65, 67, 69, 71, 72])),
            sure("C major")
        );
        assert_eq!(
            key(&scale([57, 59, 60, 62, 64, 65, 67, 69])),
            sure("A minor")
        );
        // A bare fifth, A and E, could be A major or A minor: it reads, unsure. Silence has no key.
        assert_eq!(key(&play(&[&[45, 57, 64]], 2.0)).map(|k| k.1), Some(false));
        assert_eq!(key(&play(&[&[]], 1.0)), None);
    }
}
