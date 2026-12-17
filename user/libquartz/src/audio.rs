//! Sound output and microphone input (ABI v3, Intel HD Audio).
//!
//! Samples are 48 kHz, interleaved stereo, signed 16-bit. Playback is mixed
//! with every other program and scaled by the system volume.
//!
//! ```ignore
//! let tone: Vec<i16> = ...;
//! audio::play(&tone)?;          // queue (blocks while 0.5 s is queued)
//! let n = audio::record(&mut buf)?; // microphone
//! ```

pub use quartz_abi::AudioInfo;

use crate::sys::{self, nr, Result};

pub const RATE: u32 = 48_000;

pub fn info() -> AudioInfo {
    let mut i = AudioInfo::default();
    unsafe { sys::syscall1(nr::AUDIO_INFO, &mut i as *mut _ as u64) };
    i
}

pub fn can_play() -> bool {
    info().flags & 1 != 0
}

pub fn can_record() -> bool {
    info().flags & 2 != 0
}

/// Queue as much of `samples` as fits; returns how many were taken.
pub fn write(samples: &[i16]) -> Result<usize> {
    sys::check(unsafe { sys::syscall2(nr::AUDIO_WRITE, samples.as_ptr() as u64, samples.len() as u64) }).map(|n| n as usize)
}

/// Queue all of `samples`, sleeping while the queue is full.
pub fn play(samples: &[i16]) -> Result<()> {
    let mut rest = samples;
    while !rest.is_empty() {
        let n = write(&rest[..rest.len().min(24_000)])?;
        rest = &rest[n..];
        if !rest.is_empty() {
            crate::process::sleep_ms(20);
        }
    }
    Ok(())
}

/// Take recorded samples (starts the microphone).
pub fn record(buf: &mut [i16]) -> Result<usize> {
    sys::check(unsafe { sys::syscall2(nr::AUDIO_READ, buf.as_mut_ptr() as u64, buf.len() as u64) }).map(|n| n as usize)
}

/// Input level of the last block, 0..=1000.
pub fn level() -> u32 {
    info().level
}
