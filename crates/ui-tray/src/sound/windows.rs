//! The wave-out functions of Windows.

#![allow(unsafe_code)]

use std::ptr::null_mut;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Media::Audio::{
    CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WHDR_DONE,
    waveOutClose, waveOutGetPosition, waveOutOpen, waveOutPrepareHeader, waveOutReset,
    waveOutUnprepareHeader, waveOutWrite,
};
use windows_sys::Win32::Media::{MMTIME, TIME_BYTES, TIME_SAMPLES};

use super::{BLOCK, BLOCKS, RATE};

/// A block is heard in 20 ms and at most five wait: a device that has none
/// done after this long is gone.
const STUCK: Duration = Duration::from_secs(2);
const HEADER: u32 = size_of::<WAVEHDR>() as u32;

pub struct Device {
    out: HWAVEOUT,
    /// Each stays where it is while the device has it.
    blocks: Box<[(WAVEHDR, [u8; BLOCK * 4])]>,
    next: usize,
}

impl Device {
    pub fn open() -> Option<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut out = null_mut();
        // SAFETY: both pointers are to values that live through the call.
        let opened = unsafe { waveOutOpen(&mut out, WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) };
        if opened != 0 {
            return None;
        }
        let blocks = (0..BLOCKS).map(|_| {
            // SAFETY: plain data, for which zeros are fine.
            (unsafe { std::mem::zeroed() }, [0; BLOCK * 4])
        });
        Some(Self {
            out,
            blocks: blocks.collect(),
            next: 0,
        })
    }

    /// Waits for room and gives the device a block of at most `BLOCK`
    /// samples; `false` when the device is gone.
    pub fn play(&mut self, samples: &[u8], over: impl Fn() -> bool) -> bool {
        let block = &mut self.blocks[self.next];
        // SAFETY: the header and its samples stay in place, and are written
        // only while the device does not have them.
        unsafe {
            let header = &raw mut block.0;
            let since = Instant::now();
            while !(*header).lpData.is_null()
                && (&raw const (*header).dwFlags).read_volatile() & WHDR_DONE == 0
            {
                if over() {
                    return true;
                }
                if since.elapsed() > STUCK {
                    return false;
                }
                thread::sleep(Duration::from_millis(3));
            }
            if !(*header).lpData.is_null() {
                waveOutUnprepareHeader(self.out, header, HEADER);
            }
            let size = samples.len().min(BLOCK * 4);
            block.1[..size].copy_from_slice(&samples[..size]);
            header.write(WAVEHDR {
                lpData: block.1.as_mut_ptr(),
                dwBufferLength: size as u32,
                ..std::mem::zeroed()
            });
            if waveOutPrepareHeader(self.out, header, HEADER) != 0
                || waveOutWrite(self.out, header, HEADER) != 0
            {
                (*header).lpData = null_mut();
                return false;
            }
        }
        self.next = (self.next + 1) % BLOCKS;
        true
    }

    /// Samples heard since it was opened; `None` when the device is gone.
    pub fn heard(&self) -> Option<u64> {
        let mut time = MMTIME {
            wType: TIME_SAMPLES,
            // SAFETY: plain data, for which zeros are fine.
            u: unsafe { std::mem::zeroed() },
        };
        // SAFETY: the device is open; the kind told says which field is set.
        unsafe {
            if waveOutGetPosition(self.out, &mut time, size_of::<MMTIME>() as u32) != 0 {
                return None;
            }
            match time.wType {
                TIME_SAMPLES => Some(u64::from(time.u.sample)),
                TIME_BYTES => Some(u64::from(time.u.cb) / 4),
                _ => None,
            }
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: after the reset the device has none of the blocks.
        unsafe {
            waveOutReset(self.out);
            for block in &mut self.blocks {
                if !block.0.lpData.is_null() {
                    waveOutUnprepareHeader(self.out, &mut block.0, HEADER);
                }
            }
            waveOutClose(self.out);
        }
    }
}
