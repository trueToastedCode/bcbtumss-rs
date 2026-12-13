//! `bcmtool audio-test <capture|render> [name filter] [secs]`: open a
//! Windows audio endpoint through WASAPI (shared mode) and measure the
//! stream. With the QC Ultra, `capture "Hands-Free"` opens the HFP link
//! (eSCO through the controller's isochronous USB endpoints) and `render
//! "Stereo"` streams silence over A2DP. Prints frames moved vs. expected,
//! discontinuities and the capture level, so firmware builds can be compared.

use std::time::{Duration, Instant};

use windows::core::{Interface, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eCapture, eRender, IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

fn name_of(d: &IMMDevice) -> windows::core::Result<String> {
    unsafe {
        let store = d.OpenPropertyStore(STGM_READ)?;
        let v = store.GetValue(&PKEY_Device_FriendlyName)?;
        let p: PWSTR = PropVariantToStringAlloc(&v)?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        Ok(s)
    }
}

pub fn run(args: &[&str]) -> Result<(), String> {
    let e = |e: windows::core::Error| e.to_string();
    let capture = match args.first() {
        Some(&"capture") => true,
        Some(&"render") => false,
        _ => return Err("audio-test <capture|render> [name filter] [secs]".into()),
    };
    let filter = args.get(1).copied().unwrap_or(if capture { "Hands-Free" } else { "Stereo" }).to_lowercase();
    let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(8);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(e)?;
        let coll = en.EnumAudioEndpoints(if capture { eCapture } else { eRender }, DEVICE_STATE_ACTIVE).map_err(e)?;
        let mut dev = None;
        for i in 0..coll.GetCount().map_err(e)? {
            let d = coll.Item(i).map_err(e)?;
            let n = name_of(&d).unwrap_or_default();
            println!("  endpoint: {n}");
            if dev.is_none() && n.to_lowercase().contains(&filter) {
                dev = Some((d, n));
            }
        }
        let (dev, name) = dev.ok_or(format!("no active endpoint matching '{filter}'"))?;
        println!("using {name}");
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).map_err(e)?;
        let fmt = client.GetMixFormat().map_err(e)?;
        let f: WAVEFORMATEX = *fmt;
        let is_float = f.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
            || (f.wFormatTag == WAVE_FORMAT_EXTENSIBLE && {
                let x = &*(fmt as *const WAVEFORMATEXTENSIBLE);
                x.SubFormat.data1 == WAVE_FORMAT_IEEE_FLOAT as u32
            });
        let (rate, ch, bits) = (f.nSamplesPerSec, f.nChannels, f.wBitsPerSample);
        println!("format {rate} Hz, {ch} ch, {bits} bit{}", if is_float { " float" } else { "" });
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, fmt, None).map_err(e)?;
        let t0 = Instant::now();
        let mut frames: u64 = 0;
        let mut discont = 0u32;
        let mut silent_pk = 0u32;
        let mut packets = 0u32;
        let mut sumsq = 0f64;
        let mut peak = 0f32;
        let mut first_data: Option<Duration> = None;
        if capture {
            let cc: IAudioCaptureClient = client.GetService().map_err(e)?;
            client.Start().map_err(e)?;
            while t0.elapsed() < Duration::from_secs(secs) {
                std::thread::sleep(Duration::from_millis(10));
                while cc.GetNextPacketSize().map_err(e)? > 0 {
                    let mut data = std::ptr::null_mut();
                    let mut n = 0u32;
                    let mut flags = 0u32;
                    cc.GetBuffer(&mut data, &mut n, &mut flags, None, None).map_err(e)?;
                    packets += 1;
                    if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                        discont += 1;
                    }
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                        silent_pk += 1;
                    } else if is_float && bits == 32 && n > 0 {
                        let s = std::slice::from_raw_parts(data as *const f32, (n * ch as u32) as usize);
                        for &v in s {
                            sumsq += (v as f64) * (v as f64);
                            peak = peak.max(v.abs());
                        }
                    }
                    if n > 0 && first_data.is_none() {
                        first_data = Some(t0.elapsed());
                    }
                    frames += n as u64;
                    cc.ReleaseBuffer(n).map_err(e)?;
                }
            }
            client.Stop().map_err(e)?;
        } else {
            let rc: IAudioRenderClient = client.GetService().map_err(e)?;
            let bufsize = client.GetBufferSize().map_err(e)?;
            client.Start().map_err(e)?;
            while t0.elapsed() < Duration::from_secs(secs) {
                std::thread::sleep(Duration::from_millis(10));
                let pad = client.GetCurrentPadding().map_err(e)?;
                let n = bufsize - pad;
                if n == 0 {
                    continue;
                }
                let _p = rc.GetBuffer(n).map_err(e)?;
                rc.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32).map_err(e)?;
                packets += 1;
                frames += n as u64;
            }
            // let the queued silence play out before stopping
            std::thread::sleep(Duration::from_millis(300));
            client.Stop().map_err(e)?;
            frames -= client.GetCurrentPadding().map_err(e)? as u64;
        }
        let el = t0.elapsed().as_secs_f64();
        let expected = rate as f64 * el;
        println!(
            "{:.1} s: {} frames ({:.1}% of {:.0} expected), {} packets, {} discontinuities, {} silent packets",
            el,
            frames,
            100.0 * frames as f64 / expected,
            expected,
            packets,
            discont,
            silent_pk
        );
        if capture {
            let n = (frames * ch as u64).max(1) as f64;
            println!(
                "first data after {:?}, level rms {:.4} peak {:.4}",
                first_data,
                (sumsq / n).sqrt(),
                peak
            );
        }
        let _ = Interface::as_raw(&client);
    }
    Ok(())
}
