//! All COM objects stay on the worker. Both engines produce PCM in memory.
use super::*;
#[path = "sys_registry.rs"]
mod registry;
use windows::{
    Media::SpeechSynthesis::{SpeechSynthesizer, VoiceGender, VoiceInformation},
    Storage::Streams::DataReader,
    Win32::{
        Media::{Audio::*, Speech::*},
        System::{
            Com::{StructuredStorage::CreateStreamOnHGlobal, *},
            ProcessStatus::*,
            Threading::GetCurrentProcess,
            WinRT::*,
        },
    },
    core::{Error, GUID, HSTRING, PCWSTR, Result},
};

pub struct Apartment;
impl Apartment {
    pub fn new() -> Result<Self> {
        // SAFETY: paired on the same thread after successful initialization.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

fn available() -> Result<Vec<(Voice, VoiceInformation)>> {
    let all = SpeechSynthesizer::AllVoices()?;
    let mut list = Vec::new();
    for i in 0..all.Size()? {
        let v = all.GetAt(i)?;
        let name = v.DisplayName()?.to_string_lossy();
        let natural = format!("{} {} {}", name, v.Id()?.to_string_lossy(), v.Description()?.to_string_lossy())
            .to_lowercase()
            .contains("natural");
        list.push((
            Voice {
                name,
                language: v.Language()?.to_string_lossy(),
                natural,
                gender: if v.Gender()? == VoiceGender::Female { "female" } else { "male" },
            },
            v,
        ));
    }
    list.sort_by(|(v, _), (w, _)| v.rank().cmp(&w.rank()).then_with(|| v.name.cmp(&w.name)));
    Ok(list)
}
pub fn voices() -> Result<Vec<Voice>> {
    let _apt = Apartment::new()?;
    match available() {
        Ok(v) if !v.is_empty() => Ok(v.into_iter().map(|p| p.0).collect()),
        _ => Ok(registry::desktop()?.into_iter().map(|p| p.0).collect()),
    }
}

pub struct Engine {
    token: Option<HSTRING>,
    win: Option<SpeechSynthesizer>,
    rate: f64,
    gain: f32,
    silent: bool,
    _apt: Apartment,
}
impl Engine {
    pub fn new(o: &Options, silent: bool) -> Result<Self> {
        let apt = Apartment::new()?;
        let rate = o.rate.clamp(0.5, 2.);
        let win = SpeechSynthesizer::new().and_then(|s| {
            let list = available()?;
            let selected = match &o.voice {
                Some(name) => list.iter().find(|(v, _)| v.name.eq_ignore_ascii_case(name)),
                None => list.first(),
            };
            let (_, voice) = selected.ok_or_else(Error::empty)?;
            s.SetVoice(voice)?;
            s.Options()?.SetSpeakingRate(rate)?;
            Ok(s)
        });
        let token = registry::desktop()
            .unwrap_or_default()
            .into_iter()
            .find(|(v, _)| o.voice.as_ref().is_none_or(|n| v.name.eq_ignore_ascii_case(n)))
            .map(|p| p.1);
        if o.voice.is_some() && token.is_none() && win.is_err() {
            return Err(Error::new(windows::Win32::Foundation::E_INVALIDARG, "Voice unavailable"));
        }
        Ok(Self {
            token,
            win: win.ok(),
            rate,
            gain: o.volume.clamp(0., 1.),
            silent,
            _apt: apt,
        })
    }
    fn render(&mut self, text: &str) -> Result<Clip> {
        if let Some(s) = &self.win {
            if let Ok(clip) = win_pcm(s, text) {
                return Ok(clip);
            }
            self.win = None;
        }
        sapi(text, self.rate, self.token.as_ref())
    }
}

fn win_pcm(s: &SpeechSynthesizer, text: &str) -> Result<Clip> {
    let stream = s.SynthesizeTextToStreamAsync(&HSTRING::from(text))?.join()?;
    let size = stream.Size()?;
    if size > MAX_BYTES {
        return Err(Error::empty());
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    if reader.LoadAsync(size as u32)?.join()? != size as u32 {
        return Err(Error::empty());
    }
    let mut bytes = vec![0; size as usize];
    reader.ReadBytes(&mut bytes)?;
    wave(&bytes).ok_or_else(Error::empty)
}

const MAX_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) fn wave(b: &[u8]) -> Option<Clip> {
    if b.get(..4)? != b"RIFF" || b.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut b = &b[12..];
    let mut rate = None;
    while b.len() >= 8 {
        let n = u32::from_le_bytes(b[4..8].try_into().ok()?) as usize;
        let chunk = b.get(8..8 + n)?;
        match &b[..4] {
            b"fmt " => {
                if chunk.get(..4)? != [1, 0, 1, 0] || chunk.get(14..16)? != [16, 0] {
                    return None;
                }
                rate = Some(u32::from_le_bytes(chunk[4..8].try_into().ok()?));
            }
            b"data" if n >= 2 => {
                return Some(Clip {
                    rate: rate.filter(|r| (8000..=96000).contains(r))?,
                    samples: chunk.as_chunks::<2>().0.iter().copied().map(i16::from_le_bytes).collect(),
                    backend: "WinRT",
                });
            }
            _ => {}
        }
        b = b.get(8 + n + n % 2..)?;
    }
    None
}

fn format(rate: u32) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: 1,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}
fn stage(e: Error, step: &str) -> Error {
    Error::new(e.code(), format!("SAPI {step}: {e}"))
}
fn sapi(text: &str, rate: f64, key: Option<&HSTRING>) -> Result<Clip> {
    // SPDFID_WaveFormatEx from sapi.h. Never call Speak without binding a memory stream.
    const FMT: GUID = GUID::from_u128(0xc31adbae_527f_4ff5_a230_f62bb61ff70c);
    let text = HSTRING::from(text);
    // SAFETY: initialized COM, live NUL-terminated input and output storage for the synchronous call.
    unsafe {
        let mem = CreateStreamOnHGlobal(Default::default(), true)?;
        let stream: ISpStream = CoCreateInstance(&SpStream, None, CLSCTX_INPROC_SERVER)?;
        stream.SetBaseStream(&mem, &FMT, &format(22050))?;
        let v: ISpVoice = CoCreateInstance(&SpVoice, None, CLSCTX_INPROC_SERVER).map_err(|e| stage(e, "create SpVoice"))?;
        v.SetOutput(&stream, false).map_err(|e| stage(e, "set output"))?;
        if let Some(key) = key {
            let token: ISpObjectToken = CoCreateInstance(&SpObjectToken, None, CLSCTX_INPROC_SERVER)?;
            token.SetId(PCWSTR::null(), key, false).map_err(|e| stage(e, "set token"))?;
            v.SetVoice(&token).map_err(|e| stage(e, "set voice"))?;
        }
        v.SetRate((rate.log2() * 6.).round() as i32)?;
        v.Speak(PCWSTR(text.as_ptr()), SPF_IS_NOT_XML.0 as u32, None)
            .map_err(|e| stage(e, "speak"))?;
        let mut size = 0;
        mem.Seek(0, STREAM_SEEK_END, Some(&mut size))?;
        if !(2..=MAX_BYTES).contains(&size) || size % 2 != 0 {
            return Err(Error::empty());
        }
        mem.Seek(0, STREAM_SEEK_SET, None)?;
        let mut samples = vec![0i16; size as usize / 2];
        let mut read = 0;
        mem.Read(samples.as_mut_ptr().cast(), size as u32, Some(&mut read)).ok()?;
        if read != size as u32 {
            return Err(Error::empty());
        }
        Ok(Clip {
            samples,
            rate: 22050,
            backend: "SAPI",
        })
    }
}

pub struct Device {
    client: IAudioClient,
    render: IAudioRenderClient,
    capacity: u32,
    gain: f32,
    silent: bool,
}
impl Device {
    fn open(rate: u32, gain: f32, silent: bool) -> Result<Self> {
        // SAFETY: shared mode converts the exact mono PCM format supplied by fill.
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
            let client: IAudioClient = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?.Activate(CLSCTX_ALL, None)?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                500000,
                0,
                &format(rate),
                None,
            )?;
            let render = client.GetService()?;
            Ok(Self {
                // Keep at most 30 ms of gain-adjusted audio ahead of duck commands.
                capacity: client.GetBufferSize()?.min(rate * 30 / 1000),
                client,
                render,
                gain,
                silent,
            })
        }
    }
    fn fill(&self, data: &[i16], duck: bool) -> Result<(usize, usize)> {
        // SAFETY: get/release exactly n mono frames, never exceed unpadded capacity.
        unsafe {
            let pending = self.client.GetCurrentPadding()?;
            let n = data.len().min(self.capacity.saturating_sub(pending) as usize);
            if n > 0 {
                let p = self.render.GetBuffer(n as u32)?;
                if self.silent {
                    p.write_bytes(0, n * 2);
                } else {
                    let gain = self.gain * if duck { 0.15 } else { 1. };
                    for (i, x) in data[..n].iter().enumerate() {
                        p.cast::<i16>().add(i).write_unaligned((*x as f32 * gain) as i16)
                    }
                }
                self.render
                    .ReleaseBuffer(n as u32, if self.silent { AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 } else { 0 })?;
            }
            Ok((n, pending as usize))
        }
    }
}
impl Synth for Engine {
    type Output = Device;
    fn synth(&mut self, text: &str) -> Result<Clip> {
        self.render(text)
    }
    fn open(&mut self, rate: u32) -> Result<Device> {
        Device::open(rate, self.gain, self.silent)
    }
}
impl Output for Device {
    fn write(&mut self, data: &[i16], duck: bool) -> Result<(usize, usize)> {
        self.fill(data, duck)
    }
    fn start(&mut self) -> Result<()> {
        unsafe { self.client.Start() }
    }
    fn stop(&mut self) -> Result<()> {
        unsafe {
            self.client.Stop()?;
            self.client.Reset()
        }
    }
}

/// Neural backend helper: owns the COM apartment for the audio device and creates the Windows
/// voice only when a reply has to fall back to it.
pub struct Fallback {
    engine: Option<Engine>,
    o: Options,
    silent: bool,
    _apt: Apartment,
}
impl Fallback {
    pub fn new(o: &Options, silent: bool) -> Result<Self> {
        Ok(Self {
            _apt: Apartment::new()?,
            engine: None,
            o: o.clone(),
            silent,
        })
    }
}
impl Synth for Fallback {
    type Output = Device;
    fn synth(&mut self, text: &str) -> Result<Clip> {
        let e = match &mut self.engine {
            Some(e) => e,
            None => self.engine.insert(Engine::new(&self.o, self.silent)?),
        };
        e.render(text)
    }
    fn open(&mut self, rate: u32) -> Result<Device> {
        Device::open(rate, self.o.volume.clamp(0., 1.), self.silent)
    }
    fn release(&mut self) {
        self.engine = None;
    }
}

/// The neural worker only waits, copies PCM and reacts to stop; keep it responsive while the
/// synthesis threads keep the cores busy.
pub fn raise_thread_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    // SAFETY: the pseudo handle of the calling thread is always valid.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
}

/// Peak working set and peak private bytes (commit) of this process so far.
pub fn peak_memory() -> Result<(usize, usize)> {
    let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of_val(&m) as u32;
    m.cb = size;
    // SAFETY: as in `memory`.
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut m).cast(), size)? }
    Ok((m.PeakWorkingSetSize, m.PeakPagefileUsage))
}

pub fn memory() -> Result<(usize, usize)> {
    let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of_val(&m) as u32;
    m.cb = size;
    // SAFETY: EX extends the base counters and cb specifies its full size.
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut m).cast(), size)? }
    Ok((m.WorkingSetSize, m.PrivateUsage))
}

/// Exercise the real worker and device with fixed zero PCM if the OS speech engines fail.
pub struct Probe(Apartment);
impl Probe {
    pub fn new() -> Result<Self> {
        Apartment::new().map(Self)
    }
}
impl Synth for Probe {
    type Output = Device;
    fn synth(&mut self, _: &str) -> Result<Clip> {
        Ok(Clip {
            samples: vec![0; 22050],
            rate: 22050,
            backend: "zero-PCM",
        })
    }
    fn open(&mut self, rate: u32) -> Result<Device> {
        Device::open(rate, 0., true)
    }
}

#[test]
fn parse_wave_with_metadata() {
    let mut wav =
        b"RIFF\x32\0\0\0WAVEJUNK\x01\0\0\0a\0fmt \x10\0\0\0\x01\0\x01\0\x22\x56\0\0\x44\xac\0\0\x02\0\x10\0data\x04\0\0\0\x01\0\xff\xff"
            .to_vec();
    let clip = wave(&wav).unwrap();
    assert_eq!(clip.samples, [1, -1]);
    assert_eq!(clip.rate, 22050);
    wav.pop();
    assert!(wave(&wav).is_none());
}
