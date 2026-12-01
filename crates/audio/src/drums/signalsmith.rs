//! [`super::Stretching`]'s engine off the web (#210, #213): Signalsmith Stretch (MIT, the `signalsmith-stretch`
//! crate that Lemon Studio's os-dsp builds too), a phase vocoder that changes the length at the same pitch and the
//! pitch at the same length. It renders as the library's `exact` does (os-dsp's `stretch::whole`), but [`STEP`]
//! output frames per call, so that a pad plays the start while a worker renders the rest. Its C++ does not build for
//! the browser, which keeps WSOLA.

use std::ops::Range;
use std::sync::Arc;

use signalsmith_stretch::Stretch;

use super::SampleData;

/// Output frames per call: fixed, so that a render comes out the same however its fills split it.
const STEP: usize = 1024;

pub(super) struct Signalsmith {
    st: Stretch,
    /// The source channels.
    source: Vec<Arc<[f32]>>,
    /// Source frames read in all (silence past the source's end) and the output frames processed for them before
    /// the flush: the render's own, or twice the latency for a shorter one, cut afterwards.
    input: usize,
    output: usize,
    /// Output frames processed so far.
    done: usize,
    /// The first output latency's frames, which come before the start: folded back onto it. Interleaved.
    head: Vec<f32>,
    /// Frames rendered and not taken yet, interleaved.
    ready: Vec<f32>,
}

impl Signalsmith {
    /// The render of `sample` at `ratio` times its length, `frames` frames (more than 0), and its pitch times `pitch`.
    pub(super) fn new(sample: &SampleData, ratio: f64, pitch: f64, frames: usize) -> Self {
        let source: Vec<_> = std::iter::once(&sample.left)
            .chain(&sample.right)
            .cloned()
            .collect();
        let mut st = Stretch::preset_default(source.len() as u32, sample.sample_rate.max(1));
        st.set_transpose_factor(pitch as f32, None);
        // All of the source fitted to the frames, or only its start, still at the ratio, when they stop at
        // `MAX_FRAMES`.
        let n = sample.frames();
        let n = if (n as f64 * ratio).round() as usize > frames {
            (frames as f64 / ratio).round() as usize
        } else {
            n
        };
        let output = frames.max(2 * st.output_latency() + 1);
        let input = if output > frames {
            ((n as f64 * output as f64 / frames as f64).round() as usize).max(n)
        } else {
            n
        };
        // Positioned on the start: it reads an input latency's frames whatever the source's length.
        let head = interleave(&source, 0..st.input_latency());
        st.seek(&head, input as f64 / output as f64);
        Self {
            st,
            source,
            input,
            output,
            done: 0,
            head: Vec::new(),
            ready: Vec::new(),
        }
    }

    /// Its frames `from` up to `upto`, left and right (on a stereo source): the ones after those it rendered last.
    pub(super) fn render(&mut self, from: usize, upto: usize) -> (Vec<f32>, Option<Vec<f32>>) {
        let frames = upto - from;
        let channels = self.source.len();
        let latency = self.st.output_latency();
        while self.ready.len() < frames * channels {
            if self.done == usize::MAX {
                self.ready.resize(frames * channels, 0.0);
            } else if self.done < self.output {
                let end = (self.done + STEP).min(self.output);
                let at =
                    |o: usize| (o as f64 * self.input as f64 / self.output as f64).round() as usize;
                let lead = self.st.input_latency();
                let input = interleave(&self.source, lead + at(self.done)..lead + at(end));
                let mut out = vec![0.0; (end - self.done) * channels];
                self.st.process(&input, &mut out);
                for (o, frame) in (self.done..).zip(out.chunks(channels)) {
                    let Some(i) = o.checked_sub(latency) else {
                        self.head.extend_from_slice(frame);
                        continue;
                    };
                    for (c, x) in frame.iter().enumerate() {
                        let fold = latency
                            .checked_sub(i + 1)
                            .map_or(0.0, |k| self.head[k * channels + c]);
                        self.ready.push(x - fold);
                    }
                }
                self.done = end;
            } else {
                // The last latency's frames.
                let start = self.ready.len();
                self.ready.resize(start + latency * channels, 0.0);
                self.st.flush(&mut self.ready[start..]);
                self.done = usize::MAX;
            }
        }
        let taken: Vec<f32> = self.ready.drain(..frames * channels).collect();
        let channel = |c: usize| taken.iter().skip(c).step_by(channels).copied().collect();
        (channel(0), (channels > 1).then(|| channel(1)))
    }
}

/// The source frames `frames`, interleaved; silence past its end.
fn interleave(source: &[Arc<[f32]>], frames: Range<usize>) -> Vec<f32> {
    frames
        .flat_map(|i| source.iter().map(move |c| c.get(i).copied().unwrap_or(0.0)))
        .collect()
}
