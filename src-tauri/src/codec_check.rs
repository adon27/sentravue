//! Start-up check: can this computer decode H.265 (HEVC)?
//!
//! Every camera tested on site sends H.265 only, sub streams included.
//! Sentravue decodes in WebView2, which decodes H.265 only with the graphics
//! hardware's decoder (there is no software H.265 decoder in WebView2). A
//! computer without one shows "cannot decode" on every tile, so this check
//! tells the operator why, once, at start-up.
//!
//! - Hardware: each graphics adapter is asked, through Direct3D 11 (the
//!   interface WebView2 decodes with), for the HEVC Main and Main10 decoder
//!   profiles.
//! - Windows decoder: Media Foundation is asked for any HEVC decoder
//!   component (provided by the "HEVC Video Extensions" package).
//!
//! The check is advisory: a "yes" does not prove playback (drivers can
//! still fail) and the HEVC extension's role for WebView2 is not verified
//! here. A tile's own decoder test remains the final word.

use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct AdapterHevc {
    pub name: String,
    pub vendor_id: u32,
    /// HEVC Main (8-bit) decoder profile offered.
    pub hevc_main: bool,
    /// HEVC Main10 (10-bit) decoder profile offered.
    pub hevc_main10: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct DecoderCapability {
    /// False when the check could not run (not Windows, or it failed).
    pub checked: bool,
    pub adapters: Vec<AdapterHevc>,
    /// Some graphics adapter offers HEVC Main decoding.
    pub hevc_hardware: bool,
    /// Windows has an HEVC decoder component; `None` when unknown.
    pub hevc_windows_decoder: Option<bool>,
    /// One or two sentences for the operator.
    pub summary: String,
}

impl DecoderCapability {
    /// True when H.265 video is very unlikely to play on this computer.
    pub fn h265_blocked(&self) -> bool {
        self.checked && !self.hevc_hardware
    }
}

/// Writes the operator-facing summary from the facts found.
pub fn summarise(mut c: DecoderCapability) -> DecoderCapability {
    c.summary = if !c.checked {
        "The H.265 decoding check could not run on this computer.".into()
    } else if c.hevc_hardware {
        let names: Vec<&str> = c.adapters.iter().filter(|a| a.hevc_main).map(|a| a.name.as_str()).collect();
        let mut s = format!("H.265 hardware decoding is available ({}).", names.join(", "));
        if c.hevc_windows_decoder == Some(false) {
            s.push_str(
                " Windows has no HEVC decoder component installed; if H.265 video does not play, \
                 install \"HEVC Video Extensions\" from the Microsoft Store.",
            );
        }
        s
    } else {
        "This computer's graphics hardware cannot decode H.265, and the cameras on this site send \
         H.265, so their video will not play here. Use a computer with a newer graphics chip (for \
         example Intel 6th-generation Core or later, AMD from 2016, NVIDIA GTX 950 or later), or set \
         the cameras' sub streams to H.264 on the recorders."
            .into()
    };
    c
}

/// Runs the check. Blocking (a few hundred milliseconds): call it from a
/// blocking task.
pub fn check() -> DecoderCapability {
    summarise(imp::check())
}

#[cfg(windows)]
mod imp {
    use windows::core::Interface;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11VideoDevice, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10, D3D11_SDK_VERSION,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };
    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, MFMediaType_Video, MFShutdown, MFStartup, MFTEnumEx, MFVideoFormat_HEVC, MFSTARTUP_LITE,
        MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_ENUM_FLAG_SYNCMFT, MFT_REGISTER_TYPE_INFO, MF_VERSION,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};

    use super::{AdapterHevc, DecoderCapability};

    fn adapter_hevc(adapter: &IDXGIAdapter1) -> Option<AdapterHevc> {
        // SAFETY: plain COM calls on a valid adapter; every result is checked.
        unsafe {
            let desc = adapter.GetDesc1().ok()?;
            if desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                return None; // Microsoft Basic Render Driver and the like
            }
            let len = desc.Description.iter().position(|c| *c == 0).unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..len]).trim().to_string();
            let mut out = AdapterHevc { name, vendor_id: desc.VendorId, ..Default::default() };
            let mut device: Option<ID3D11Device> = None;
            let created = D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            );
            // No video device on this adapter: report it without HEVC.
            let Some(video) = created.ok().and(device).and_then(|d| d.cast::<ID3D11VideoDevice>().ok()) else {
                return Some(out);
            };
            for i in 0..video.GetVideoDecoderProfileCount() {
                match video.GetVideoDecoderProfile(i) {
                    Ok(g) if g == D3D11_DECODER_PROFILE_HEVC_VLD_MAIN => out.hevc_main = true,
                    Ok(g) if g == D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10 => out.hevc_main10 = true,
                    _ => {}
                }
            }
            Some(out)
        }
    }

    fn adapters() -> Option<Vec<AdapterHevc>> {
        // SAFETY: as above.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut out = Vec::new();
            for i in 0..16 {
                let Ok(adapter) = factory.EnumAdapters1(i) else { break };
                if let Some(a) = adapter_hevc(&adapter) {
                    out.push(a);
                }
            }
            Some(out)
        }
    }

    /// Any HEVC decoder registered with Media Foundation (hardware or the
    /// software one from "HEVC Video Extensions").
    fn windows_decoder() -> Option<bool> {
        // SAFETY: COM and Media Foundation are initialised and shut down on
        // this thread; the activation array returned by MFTEnumEx is
        // released element by element and then freed with CoTaskMemFree.
        unsafe {
            let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let mf = MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok();
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_HEVC };
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            let result = MFTEnumEx(
                MFT_CATEGORY_VIDEO_DECODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input),
                None,
                &mut list,
                &mut count,
            );
            if !list.is_null() {
                for i in 0..count as usize {
                    drop(std::ptr::read(list.add(i)));
                }
                CoTaskMemFree(Some(list as *const _));
            }
            if mf {
                let _ = MFShutdown();
            }
            if com {
                CoUninitialize();
            }
            result.ok().map(|_| count > 0)
        }
    }

    pub fn check() -> DecoderCapability {
        let Some(adapters) = adapters() else { return DecoderCapability::default() };
        let hevc_hardware = adapters.iter().any(|a| a.hevc_main);
        DecoderCapability {
            checked: true,
            adapters,
            hevc_hardware,
            hevc_windows_decoder: windows_decoder(),
            summary: String::new(),
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn check() -> super::DecoderCapability {
        super::DecoderCapability::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_tell_the_operator_what_to_do() {
        let blocked = summarise(DecoderCapability {
            checked: true,
            adapters: vec![AdapterHevc { name: "Intel HD 4600".into(), ..Default::default() }],
            ..Default::default()
        });
        assert!(blocked.h265_blocked());
        assert!(blocked.summary.contains("cannot decode H.265") && blocked.summary.contains("H.264"));

        let ok_no_ext = summarise(DecoderCapability {
            checked: true,
            hevc_hardware: true,
            hevc_windows_decoder: Some(false),
            adapters: vec![AdapterHevc {
                name: "NVIDIA GeForce GTX 1630".into(),
                hevc_main: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        assert!(!ok_no_ext.h265_blocked());
        assert!(ok_no_ext.summary.contains("GTX 1630") && ok_no_ext.summary.contains("HEVC Video Extensions"));

        let unknown = summarise(DecoderCapability::default());
        assert!(!unknown.h265_blocked(), "an unknown result never blocks or alarms");
    }

    #[tokio::test]
    async fn startup_check_stores_its_result_and_warns_only_when_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::open_in_memory().await.unwrap();
        let core = crate::app::Core::start_with_db(db, crate::app::AppPaths::new(dir.path())).await.unwrap();
        assert!(core.decoder.get().is_none(), "not run until the application starts it");
        core.check_decoder().await;
        let cap = core.decoder.get().expect("stored").clone();
        let warnings = core
            .events
            .list(&Default::default(), None)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == crate::events::kind::DECODER_SUPPORT)
            .count();
        assert_eq!(warnings, usize::from(cap.h265_blocked()));
    }

    /// Runs the real check on this machine: it must finish and report the
    /// adapters it saw, whatever they support.
    #[cfg(windows)]
    #[test]
    fn real_check_completes() {
        let c = check();
        assert!(c.checked, "DXGI is available on any Windows 10/11 machine");
        assert!(!c.summary.is_empty());
        eprintln!("decoder check on this machine: {c:?}");
    }
}
