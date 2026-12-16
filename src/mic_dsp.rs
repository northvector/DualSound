//! The playback thread only queues reference audio. All filtering runs on the mic worker.
use aec3::{nodes::audio::AudioFormat, pipelines::linear};
use parking_lot::Mutex;
use std::collections::VecDeque;

const FRAME: usize = 480; // 10 ms at 48 kHz
const MAX_BUFFER: usize = FRAME * 8;

#[derive(Default)]
struct State {
    boost_db: u8,
    enabled: bool,
    failed: bool,
    generation: u64,
    reference: VecDeque<f32>,
}

#[derive(Default)]
pub struct Controls(Mutex<State>);

impl Controls {
    pub fn configure(&self, boost_db: u8, enabled: bool, reset: bool) {
        let mut state = self.0.lock();
        state.boost_db = boost_db;
        if state.enabled != enabled || reset {
            state.generation = state.generation.wrapping_add(1);
            state.reference.clear();
            state.enabled = enabled;
            state.failed = false;
        }
    }

    pub fn render(&self, stereo: &[f32]) {
        let mut state = self.0.lock();
        if !state.enabled || state.failed {
            return;
        }
        // Playback arrives in 1024-sample bursts. Keep fractional frames across reports,
        // but discard old playback if the Windows capture client stops reading.
        if state.reference.len() + stereo.len() / 2 > MAX_BUFFER {
            state.reference.clear();
            state.generation = state.generation.wrapping_add(1);
        }
        state
            .reference
            .extend(stereo.chunks_exact(2).map(|p| (p[0] + p[1]) * 0.5));
    }

    pub fn failed(&self) -> bool {
        self.0.lock().failed
    }

    fn fail(&self, generation: u64) {
        let mut state = self.0.lock();
        if state.generation == generation {
            state.failed = true;
            state.reference.clear();
        }
    }
}

#[derive(Default)]
pub struct Processor {
    generation: Option<u64>,
    filter: Option<linear::LinearPipeline>,
    pending: VecDeque<f32>,
}

impl Processor {
    pub fn process(&mut self, controls: &Controls, pcm: &mut [i16; FRAME]) {
        let (boost_db, enabled, generation) = {
            let mut state = controls.0.lock();
            if self.generation != Some(state.generation) {
                self.pending.clear();
            }
            self.pending.append(&mut state.reference);
            (state.boost_db, state.enabled, state.generation)
        };

        if self.generation != Some(generation) {
            self.generation = Some(generation);
            self.filter = None;
            if enabled {
                let format = AudioFormat::ten_ms(48_000, 1);
                self.filter = linear::builder(format, format)
                    .enable_gain_controller2(false)
                    .enable_noise_suppression(false)
                    .enable_post_filter(false)
                    .build()
                    .ok();
                if self.filter.is_none() {
                    controls.fail(generation);
                }
            }
        }

        if let Some(filter) = self.filter.as_mut() {
            // AEC3 accepts asynchronous render and capture frames and estimates the
            // acoustic delay. Never hold the playback queue lock while running it.
            let mut render = [0.0; FRAME];
            while self.pending.len() >= FRAME {
                for (dest, value) in render.iter_mut().zip(self.pending.drain(..FRAME)) {
                    *dest = value;
                }
                if filter.handle_render_frame(&render).is_err() {
                    controls.fail(generation);
                    self.filter = None;
                    boost(pcm, boost_db);
                    return;
                }
            }
            let input = pcm.map(|v| v as f32 / 32768.0);
            let mut output = [0.0; FRAME];
            match filter.process_capture_frame(&input, &mut output) {
                Ok(true) => {
                    for (dst, sample) in pcm.iter_mut().zip(output) {
                        *dst = (sample * 32768.0).round() as i16;
                    }
                }
                Ok(false) => {}
                Err(_) => {
                    controls.fail(generation);
                    self.filter = None; // keep the unfiltered mic working
                }
            }
        }
        boost(pcm, boost_db);
    }
}

fn boost(pcm: &mut [i16], db: u8) {
    if db == 0 {
        return;
    }
    let gain = 10.0_f32.powf(db as f32 / 20.0);
    for sample in pcm {
        let x = *sample as f32 * gain;
        // Smoothly approach full scale for loud peaks. Quiet speech gets the full gain.
        let level = if x.abs() > 26_000.0 {
            x.signum() * (26_000.0 + 6767.0 * ((x.abs() - 26_000.0) / 6767.0).tanh())
        } else {
            x
        };
        *sample = level.round() as i16;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boost_preserves_bypass_and_limits_peaks() {
        let mut pcm = [i16::MIN, -1000, 0, 1000, i16::MAX];
        let raw = pcm;
        boost(&mut pcm, 0);
        assert_eq!(pcm, raw);
        boost(&mut pcm, 6);
        assert_eq!(pcm, [-32767, -1995, 0, 1995, 32767]);
    }

    #[test]
    fn delayed_echo_is_attenuated() {
        let controls = Controls::default();
        controls.configure(0, true, false);
        let mut dsp = Processor::default();
        let mut delay = VecDeque::from([0i16; FRAME * 8]);
        let mut seed = 42u32;
        let mut before = 0.0;
        let mut after = 0.0;
        let energy = |pcm: &[i16]| pcm.iter().map(|&v| (v as f64).powi(2)).sum::<f64>();
        for i in 0..500 {
            // Same cadence as the two asynchronous audio paths in the controller.
            if delay.len() < FRAME * 9 {
                let render = [0.0; 1024].map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed as i32 as f32) / 8.0e9
                });
                let stereo: Vec<_> = render.iter().flat_map(|&v| [v, v]).collect();
                controls.render(&stereo);
                delay.extend(render.map(|v| (v * 12000.0) as i16));
            }
            let mut mic = [0; FRAME].map(|_| delay.pop_front().unwrap());
            if i >= 400 {
                before += energy(&mic);
            }
            dsp.process(&controls, &mut mic);
            if i >= 400 {
                after += energy(&mic);
            }
        }
        assert!(dsp.filter.is_some());
        eprintln!(
            "Synthetic echo reduction: {:.1} dB",
            10.0 * (before / after).log10()
        );
        assert!(after < before * 0.1, "energy ratio {}", after / before);
        // Speech with no playback must still pass through the active filter.
        let mut voice_energy = 0.0;
        for i in 0..100 {
            controls.render(&[0.0; FRAME * 2]);
            let mut speech =
                std::array::from_fn(|j| (6000.0 * ((i * FRAME + j) as f32 * 0.04).sin()) as i16);
            dsp.process(&controls, &mut speech);
            if i >= 80 {
                voice_energy += energy(&speech);
            }
        }
        assert!(voice_energy > 20.0 * FRAME as f64 * 1000.0_f64.powi(2));
        controls.configure(6, false, false);
        let mut speech = [1000; FRAME];
        dsp.process(&controls, &mut speech);
        assert_eq!(speech, [1995; FRAME]);
    }
}
