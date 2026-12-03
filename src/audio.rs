use std::collections::VecDeque;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::core::{GUID, HSTRING};

const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

/// Active WASAPI audio endpoint info for Settings device selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
}

/// Enumerates active WASAPI output (`is_output = true`) or microphone (`is_output = false`) devices.
pub fn list_audio_devices(is_output: bool) -> Vec<AudioDeviceInfo> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let com_ok = hr.is_ok();
        let mut out = Vec::new();
        let enumerator: windows::core::Result<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL);
        if let Ok(enumerator) = enumerator {
            let flow = if is_output { eRender } else { eCapture };
            if let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) {
                let count = collection.GetCount().unwrap_or(0);
                for idx in 0..count {
                    let Ok(dev) = collection.Item(idx) else {
                        continue;
                    };
                    let Ok(id_pwstr) = dev.GetId() else {
                        continue;
                    };
                    let id = id_pwstr.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(id_pwstr.0 as *const _));
                    if id.is_empty() {
                        continue;
                    }
                    let mut name = id.clone();
                    if let Ok(store) = dev.OpenPropertyStore(STGM_READ) {
                        if let Ok(prop) = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME) {
                            let s = prop.to_string();
                            if !s.is_empty() {
                                name = s;
                            }
                        }
                    }
                    out.push(AudioDeviceInfo { id, name });
                }
            }
        }
        if com_ok {
            CoUninitialize();
        }
        out
    }
}

const TARGET_SAMPLE_RATE: usize = 48_000;
const TARGET_CHANNELS: usize = 2;
const MAX_QUEUED_SAMPLES: usize = TARGET_SAMPLE_RATE * TARGET_CHANNELS; // 1s interleaved stereo

const WAVE_FORMAT_PCM_TAG: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;

const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SampleKind {
    Float32,
    Pcm16,
}

#[derive(Debug, Clone, Copy)]
struct SourceFormat {
    sample_rate: u32,
    channels: usize,
    bits_per_sample: u16,
    kind: SampleKind,
}

/// Captures optional WASAPI system loopback + microphone streams and mixes them into
/// 48 kHz 16-bit stereo PCM chunks synchronized with video frame timing.
pub struct AudioMixer {
    sys_buf: Arc<Mutex<VecDeque<f32>>>,
    mic_buf: Arc<Mutex<VecDeque<f32>>>,
    sys_enabled: Arc<AtomicBool>,
    mic_enabled: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    has_sys: bool,
    has_mic: bool,
    threads: Vec<JoinHandle<()>>,
}

impl AudioMixer {
    /// Starts background WASAPI capture threads for system loopback and microphone.
    ///
    /// Gracefully skips unavailable devices instead of failing screen recording.
    pub fn start(
        sys_enabled: Arc<AtomicBool>,
        mic_enabled: Arc<AtomicBool>,
        paused: Arc<AtomicBool>,
        sys_device_id: Option<String>,
        mic_device_id: Option<String>,
    ) -> Self {
        let sys_buf = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_QUEUED_SAMPLES)));
        let mic_buf = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_QUEUED_SAMPLES)));
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();

        let (sys_ready_tx, sys_ready_rx) = std::sync::mpsc::channel();
        {
            let buf = sys_buf.clone();
            let en = sys_enabled.clone();
            let p = paused.clone();
            let st = stop.clone();
            if let Ok(jh) = thread::Builder::new()
                .name("lumen-audio-sys".to_owned())
                .spawn(move || capture_loop(true, sys_device_id, buf, en, p, st, sys_ready_tx))
            {
                threads.push(jh);
            }
        }

        let (mic_ready_tx, mic_ready_rx) = std::sync::mpsc::channel();
        {
            let buf = mic_buf.clone();
            let en = mic_enabled.clone();
            let p = paused.clone();
            let st = stop.clone();
            if let Ok(jh) = thread::Builder::new()
                .name("lumen-audio-mic".to_owned())
                .spawn(move || capture_loop(false, mic_device_id, buf, en, p, st, mic_ready_tx))
            {
                threads.push(jh);
            }
        }

        let has_sys = sys_ready_rx
            .recv_timeout(Duration::from_millis(250))
            .unwrap_or(false);
        let has_mic = mic_ready_rx
            .recv_timeout(Duration::from_millis(250))
            .unwrap_or(false);

        Self {
            sys_buf,
            mic_buf,
            sys_enabled,
            mic_enabled,
            paused,
            stop,
            has_sys,
            has_mic,
            threads,
        }
    }

    /// Returns `true` if at least one WASAPI audio endpoint initialized successfully.
    pub fn has_any_stream(&self) -> bool {
        self.has_sys || self.has_mic
    }

    /// Drains up to `target_frames` stereo frames, mixing active streams and padding silence
    /// as needed so audio timestamps remain aligned with elapsed video duration.
    pub fn drain_pcm16_stereo(&self, target_frames: usize) -> Vec<i16> {
        if target_frames == 0 {
            return Vec::new();
        }
        let sample_count = target_frames * TARGET_CHANNELS;
        let sys_on = self.has_sys && self.sys_enabled.load(Ordering::Relaxed);
        let mic_on = self.has_mic && self.mic_enabled.load(Ordering::Relaxed);
        let is_paused = self.paused.load(Ordering::Relaxed);

        let sys_samples = drain_queue(&self.sys_buf, sample_count, !is_paused && sys_on);
        let mic_samples = drain_queue(&self.mic_buf, sample_count, !is_paused && mic_on);

        mix_stereo_to_pcm16(&sys_samples, &mic_samples, sample_count)
    }

    /// Signals background audio capture threads to stop and joins them cleanly.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for jh in self.threads.drain(..) {
            let _ = jh.join();
        }
    }
}

impl Drop for AudioMixer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn drain_queue(buf: &Arc<Mutex<VecDeque<f32>>>, count: usize, keep: bool) -> Vec<f32> {
    let mut lock = buf.lock().expect("audio queue lock");
    if !keep {
        lock.clear();
        return Vec::new();
    }
    let avail = lock.len().min(count);
    let mut out = Vec::with_capacity(avail);
    for _ in 0..avail {
        if let Some(v) = lock.pop_front() {
            out.push(v);
        }
    }
    out
}

/// Mixes two float32 interleaved stereo streams into 16-bit signed PCM of length `sample_count`.
pub fn mix_stereo_to_pcm16(sys: &[f32], mic: &[f32], sample_count: usize) -> Vec<i16> {
    let mut out = Vec::with_capacity(sample_count);
    for i in 0..sample_count {
        let s = sys.get(i).copied().unwrap_or(0.0);
        let m = mic.get(i).copied().unwrap_or(0.0);
        let mixed = (s + m).clamp(-1.0, 1.0);
        out.push((mixed * 32767.0).round() as i16);
    }
    out
}

fn capture_loop(
    is_loopback: bool,
    device_id: Option<String>,
    queue: Arc<Mutex<VecDeque<f32>>>,
    enabled: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    ready_tx: std::sync::mpsc::Sender<bool>,
) {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let com_ok = hr.is_ok();

        let setup = init_wasapi_client(is_loopback, device_id.as_deref());
        let Ok((client, capture_client, fmt)) = setup else {
            let _ = ready_tx.send(false);
            if com_ok {
                CoUninitialize();
            }
            return;
        };

        if client.Start().is_err() {
            let _ = ready_tx.send(false);
            if com_ok {
                CoUninitialize();
            }
            return;
        }
        let _ = ready_tx.send(true);

        while !stop.load(Ordering::SeqCst) {
            let mut packet_frames = match capture_client.GetNextPacketSize() {
                Ok(n) => n,
                Err(_) => break,
            };

            if packet_frames == 0 {
                thread::sleep(Duration::from_millis(8));
                continue;
            }

            while packet_frames > 0 && !stop.load(Ordering::SeqCst) {
                let mut data_ptr: *mut u8 = null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                if capture_client
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }

                let active = enabled.load(Ordering::Relaxed) && !paused.load(Ordering::Relaxed);
                if active && num_frames > 0 {
                    let is_silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                    let converted = if is_silent || data_ptr.is_null() {
                        let out_frames =
                            ((num_frames as usize) * TARGET_SAMPLE_RATE) / fmt.sample_rate as usize;
                        vec![0.0f32; out_frames * TARGET_CHANNELS]
                    } else {
                        let bytes_per_frame =
                            fmt.channels * (fmt.bits_per_sample as usize / 8);
                        let raw_slice = std::slice::from_raw_parts(
                            data_ptr,
                            (num_frames as usize) * bytes_per_frame,
                        );
                        resample_to_48k_stereo(raw_slice, num_frames as usize, fmt)
                    };

                    if !converted.is_empty() {
                        let mut lock = queue.lock().expect("audio queue lock");
                        for sample in converted {
                            if lock.len() >= MAX_QUEUED_SAMPLES {
                                lock.pop_front();
                            }
                            lock.push_back(sample);
                        }
                    }
                } else if !active {
                    queue.lock().expect("audio queue lock").clear();
                }

                let _ = capture_client.ReleaseBuffer(num_frames);
                packet_frames = match capture_client.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(_) => 0,
                };
            }
        }

        let _ = client.Stop();
        if com_ok {
            CoUninitialize();
        }
    }
}

unsafe fn init_wasapi_client(
    is_loopback: bool,
    device_id: Option<&str>,
) -> windows::core::Result<(IAudioClient, IAudioCaptureClient, SourceFormat)> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let flow = if is_loopback { eRender } else { eCapture };
        let device = match device_id.filter(|id| !id.is_empty()) {
            Some(id) => enumerator
                .GetDevice(&HSTRING::from(id))
                .or_else(|_| enumerator.GetDefaultAudioEndpoint(flow, eConsole))?,
            None => enumerator.GetDefaultAudioEndpoint(flow, eConsole)?,
        };
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let mix_ptr = client.GetMixFormat()?;
        let fmt = parse_wave_format(mix_ptr);
        let flags = if is_loopback {
            AUDCLNT_STREAMFLAGS_LOOPBACK
        } else {
            0
        };
        let init_res = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            1_000_000, // 100 ms buffer
            0,
            mix_ptr,
            None,
        );
        CoTaskMemFree(Some(mix_ptr as *const _));
        init_res?;
        let Some(src_fmt) = fmt else {
            return Err(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_FAIL,
            ));
        };
        let capture: IAudioCaptureClient = client.GetService()?;
        Ok((client, capture, src_fmt))
    }
}

unsafe fn parse_wave_format(ptr: *const WAVEFORMATEX) -> Option<SourceFormat> {
    if ptr.is_null() {
        return None;
    }
    let wf = unsafe { *ptr };
    let channels = (wf.nChannels as usize).max(1);
    let sample_rate = wf.nSamplesPerSec.max(8_000);
    let bits = wf.wBitsPerSample;

    let kind = match wf.wFormatTag {
        WAVE_FORMAT_IEEE_FLOAT_TAG if bits == 32 => SampleKind::Float32,
        WAVE_FORMAT_PCM_TAG if bits == 16 => SampleKind::Pcm16,
        WAVE_FORMAT_EXTENSIBLE_TAG => {
            let ext = unsafe { *(ptr as *const WAVEFORMATEXTENSIBLE) };
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                SampleKind::Float32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM && bits == 16 {
                SampleKind::Pcm16
            } else {
                return None;
            }
        }
        _ => return None,
    };

    Some(SourceFormat {
        sample_rate,
        channels,
        bits_per_sample: bits,
        kind,
    })
}

fn decode_stereo_frame(raw: &[u8], frame_idx: usize, fmt: SourceFormat) -> [f32; 2] {
    let ch = fmt.channels;
    let bps = fmt.bits_per_sample as usize / 8;
    let base = frame_idx * ch * bps;

    let read_ch = |c: usize| -> f32 {
        let off = base + c * bps;
        if off + bps > raw.len() {
            return 0.0;
        }
        match fmt.kind {
            SampleKind::Float32 => {
                f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
                    .clamp(-1.0, 1.0)
            }
            SampleKind::Pcm16 => {
                (i16::from_le_bytes([raw[off], raw[off + 1]]) as f32 / 32768.0).clamp(-1.0, 1.0)
            }
        }
    };

    let l = read_ch(0);
    let r = if ch >= 2 { read_ch(1) } else { l };
    [l, r]
}

fn resample_to_48k_stereo(raw: &[u8], in_frames: usize, fmt: SourceFormat) -> Vec<f32> {
    if in_frames == 0 {
        return Vec::new();
    }
    if fmt.sample_rate as usize == TARGET_SAMPLE_RATE {
        let mut out = Vec::with_capacity(in_frames * TARGET_CHANNELS);
        for i in 0..in_frames {
            let [l, r] = decode_stereo_frame(raw, i, fmt);
            out.push(l);
            out.push(r);
        }
        return out;
    }

    let out_frames = ((in_frames as u64 * TARGET_SAMPLE_RATE as u64) / fmt.sample_rate as u64)
        .max(1) as usize;
    let mut out = Vec::with_capacity(out_frames * TARGET_CHANNELS);
    let ratio = fmt.sample_rate as f64 / TARGET_SAMPLE_RATE as f64;

    for i in 0..out_frames {
        let pos = i as f64 * ratio;
        let idx0 = (pos.floor() as usize).min(in_frames - 1);
        let idx1 = (idx0 + 1).min(in_frames - 1);
        let frac = (pos - idx0 as f64) as f32;
        let [l0, r0] = decode_stereo_frame(raw, idx0, fmt);
        let [l1, r1] = decode_stereo_frame(raw, idx1, fmt);
        out.push(l0 + (l1 - l0) * frac);
        out.push(r0 + (r1 - r0) * frac);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_and_mix_converts_to_48k_stereo_pcm16() {
        // 480 mono PCM16 frames at 24 kHz (20 ms) -> should resample to 960 stereo frames at 48 kHz.
        let mut raw = Vec::with_capacity(480 * 2);
        for i in 0..480 {
            let sample: i16 = if i % 2 == 0 { 16384 } else { -16384 };
            raw.extend_from_slice(&sample.to_le_bytes());
        }
        let fmt = SourceFormat {
            sample_rate: 24_000,
            channels: 1,
            bits_per_sample: 16,
            kind: SampleKind::Pcm16,
        };
        let resampled = resample_to_48k_stereo(&raw, 480, fmt);
        assert_eq!(resampled.len(), 960 * 2);

        let mixed = mix_stereo_to_pcm16(&[0.5, -0.5, 0.8], &[0.25, -0.75, 0.5], 3);
        assert_eq!(mixed[0], 24575);
        assert_eq!(mixed[1], -32767);
        assert_eq!(mixed[2], 32767);
    }
}
