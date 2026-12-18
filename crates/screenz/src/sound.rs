use crate::{log, trace::Trace};
use screenz_win::QpcClock;
use std::{
    f64::consts::TAU,
    sync::{
        Once, OnceLock,
        mpsc::{self, Sender},
    },
};
use windows::{
    Win32::{
        Media::Audio::{Endpoints::IAudioEndpointVolume, *},
        System::Com::*,
    },
    core::PCWSTR,
};

const RATE: u32 = 48000;
const FADE: usize = 144;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sound {
    #[default]
    Pop,
    Tick,
    Blip,
    Glass,
    Off,
}

impl Sound {
    const ALL: [Self; 4] = [Self::Pop, Self::Tick, Self::Blip, Self::Glass];

    pub fn name(self) -> &'static str {
        match self {
            Self::Pop => "pop",
            Self::Tick => "tick",
            Self::Blip => "blip",
            Self::Glass => "glass",
            Self::Off => "off",
        }
    }
    pub fn parse(value: &str) -> Self {
        Self::ALL
            .into_iter()
            .chain([Self::Off])
            .find(|s| s.name() == value)
            .unwrap_or_default()
    }
    fn duration_ms(self) -> u32 {
        match self {
            Self::Pop => 60,
            Self::Tick => 25,
            Self::Blip => 80,
            Self::Glass => 90,
            Self::Off => 0,
        }
    }
    fn sample(self, t: f64) -> f64 {
        let envelope = |t: f64, attack: f64, decay: f64| (t / attack).min(1.) * (-t / decay).exp();
        let tone = |frequency: f64| (TAU * frequency * t).sin();
        match self {
            Self::Pop => {
                let phase = TAU * (520. * t + 480. * 0.012 * (1. - (-t / 0.012).exp()));
                phase.sin() * envelope(t, 0.002, 0.014)
            }
            Self::Tick => (tone(2400.) + 0.3 * tone(4800.)) * envelope(t, 0.0005, 0.004),
            Self::Blip if t < 0.030 => tone(1320.) * envelope(t, 0.002, 0.012),
            Self::Blip => {
                let u = t - 0.030;
                (TAU * 1980. * u).sin() * envelope(u, 0.002, 0.016)
            }
            Self::Glass => {
                (tone(1760.) + 0.35 * tone(3520.) + 0.15 * tone(5280.)) * envelope(t, 0.001, 0.022)
            }
            Self::Off => 0.,
        }
    }
    fn wave(self, volume: u8) -> Vec<u8> {
        let count = (RATE * self.duration_ms() / 1000) as usize;
        let samples: Vec<_> = (0..count)
            .map(|i| self.sample(i as f64 / f64::from(RATE)))
            .collect();
        let peak = samples.iter().fold(0_f64, |m, v| m.max(v.abs()));
        let gain = 0.4 * f64::from(i16::MAX) * f64::from(volume) / 100. / peak.max(f64::EPSILON);
        let bytes = count as u32 * 2;
        let mut wav = Vec::with_capacity(44 + bytes as usize);
        wav.extend(b"RIFF");
        wav.extend((36 + bytes).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(RATE.to_le_bytes());
        wav.extend((RATE * 2).to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(bytes.to_le_bytes());
        for (i, v) in samples.into_iter().enumerate() {
            let fade = ((count - 1 - i) as f64 / FADE as f64).min(1.);
            wav.extend(((v * gain * fade).round() as i16).to_le_bytes());
        }
        wav
    }
}

fn log_once(message: impl AsRef<str>) {
    static REPORTED: Once = Once::new();
    REPORTED.call_once(|| log::record(message));
}

fn check_output_once(check: &Once, probe: impl FnOnce() -> windows::core::Result<bool>) {
    check.call_once(|| match probe() {
        Ok(true) => log_once("sound: output muted"),
        Err(error) => log_once(format!("sound: output device check failed: {error}")),
        Ok(false) => {}
    });
}

fn muted() -> windows::core::Result<bool> {
    // This worker has its own COM apartment. Release all interfaces before uninitializing it.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let result = (|| {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            Ok(volume.GetMute()?.as_bool() || volume.GetMasterVolumeLevelScalar()? == 0.)
        })();
        CoUninitialize();
        result
    }
}

#[derive(Default)]
pub struct Player(Option<Sender<Trace>>);
impl Player {
    pub fn new(sound: Sound, volume: u8, clock: QpcClock) -> Self {
        if sound == Sound::Off || volume == 0 || cfg!(test) {
            return Self::default();
        }
        // SND_ASYNC retains the pointer. Requested waveforms live until process exit.
        static BANK: [[OnceLock<Vec<u8>>; 101]; 4] =
            [const { [const { OnceLock::new() }; 101] }; 4];
        let wav = BANK[sound as usize][volume as usize].get_or_init(|| sound.wave(volume));
        let (tx, rx) = mpsc::channel::<Trace>();
        match std::thread::Builder::new()
            .name("capture sound".into())
            .spawn(move || {
                for mut trace in rx {
                    let accepted = unsafe {
                        PlaySoundW(
                            PCWSTR(wav.as_ptr().cast()),
                            None,
                            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
                        )
                    };
                    trace.sound_returned = clock.now();
                    if trace.trigger != 0 {
                        trace.save();
                    }
                    if !accepted.as_bool() {
                        log_once("sound: PlaySoundW failed");
                    } else {
                        static CHECK: Once = Once::new();
                        check_output_once(&CHECK, muted);
                    }
                }
            }) {
            Ok(_) => Self(Some(tx)),
            Err(error) => {
                log_once(format!("sound: worker failed: {error}"));
                Self::default()
            }
        }
    }

    pub fn scroll_success(&self) {
        if let Some(sender) = &self.0
            && sender.send(Trace::default()).is_err()
        {
            log_once("sound: worker disconnected");
        }
    }
    pub fn success(&self, trace: Trace) {
        if let Some(sender) = &self.0 {
            if let Err(error) = sender.send(trace) {
                log_once("sound: worker disconnected");
                error.0.save();
            }
        } else {
            trace.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn output_probe_runs_once_without_playing_audio() {
        let check = Once::new();
        let mut calls = 0;
        for _ in 0..3 {
            check_output_once(&check, || {
                calls += 1;
                Ok(false)
            });
        }
        assert_eq!(calls, 1);
    }
    #[test]
    fn four_mono_waves_have_the_expected_duration_peak_and_fade() {
        for (sound, ms) in Sound::ALL.into_iter().zip([60, 25, 80, 90]) {
            for volume in [0, 60, 100] {
                let wave = sound.wave(volume);
                assert_eq!(wave.len(), 44 + ms * 96);
                assert_eq!(&wave[0..4], b"RIFF");
                assert_eq!(&wave[20..24], &[1, 0, 1, 0]);
                assert_eq!(&wave[24..28], &RATE.to_le_bytes());
                assert_eq!(&wave[34..36], &16u16.to_le_bytes());
                let pcm: Vec<_> = wave[44..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| i16::from_le_bytes(*b))
                    .collect();
                assert!(pcm.first() == Some(&0) && pcm.last() == Some(&0));
                assert!(
                    (0..pcm.len()).all(|i| sound.sample(i as f64 / f64::from(RATE)).is_finite())
                );
                let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap();
                assert!((f64::from(peak) - 0.4 * 32767. * f64::from(volume) / 100.).abs() < 1.);
            }
        }
    }
}
