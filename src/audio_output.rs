// SPDX-License-Identifier: AGPL-3.0-or-later
//! The sound output of the player: a device of this Mac, and Dolby and
//! DTS as they are for a receiver ("passthrough"). Settings > Playback >
//! Audio has both; the config of this Mac keeps them.
//!
//! The devices come from CoreAudio, not from mpv's `audio-device-list`:
//! reading that property makes libmpv listen for device changes for the
//! rest of the process, and that listener is the code that crashed the
//! app (mpv-player/mpv#18274; the fixes are in `vendor/mpv/patches`, a
//! teardown race is still open upstream). The list is read when the
//! settings open their choices and before a play.

use gpui_kit::Context;

use crate::{app::Bloom, config::AudioDevice};

/// The codecs mpv hands to the output as they are (`--audio-spdif`).
/// The names are those of mpv 0.41's DOCS/man/options.rst; "dts" is
/// the DTS core and "dts-hd" is DTS-HD MA.
const PASSTHROUGH: &str = "ac3,eac3,dts,dts-hd,truehd";

/// mpv's `audio-device` for a choice: the device when it is there now,
/// else the output of the system. A device that is away must not be
/// named: mpv would play with no sound.
pub fn device_option(chosen: Option<&AudioDevice>, present: &[AudioDevice]) -> String {
    match chosen.filter(|device| present.iter().any(|p| p.uid == device.uid)) {
        Some(device) => format!("coreaudio/{}", device.uid),
        None => "auto".to_string(),
    }
}

/// mpv's `audio-spdif` for the setting.
pub fn spdif_option(passthrough: bool) -> &'static str {
    if passthrough { PASSTHROUGH } else { "" }
}

/// CoreAudio, as far as this file needs it.
#[cfg(target_os = "macos")]
mod hal {
    use core_foundation::{base::TCFType, string::{CFString, CFStringRef}};
    use std::{ffi::c_void, mem::size_of, ptr};

    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }
    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyDataSize(object: u32, address: *const Address, qualifier_size: u32, qualifier: *const c_void, size: *mut u32) -> i32;
        fn AudioObjectGetPropertyData(object: u32, address: *const Address, qualifier_size: u32, qualifier: *const c_void, size: *mut u32, data: *mut c_void) -> i32;
    }
    pub const fn code(text: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*text)
    }
    pub const SYSTEM: u32 = 1;
    pub const GLOBAL: u32 = code(b"glob");
    pub const OUTPUT: u32 = code(b"outp");

    /// A property that is a list of 32-bit values (object ids).
    pub fn ids(object: u32, selector: &[u8; 4], scope: u32) -> Vec<u32> {
        bytes(object, selector, scope).chunks_exact(4).map(|id| u32::from_ne_bytes([id[0], id[1], id[2], id[3]])).collect()
    }

    /// The bytes of a property; empty when the object has it not.
    pub fn bytes(object: u32, selector: &[u8; 4], scope: u32) -> Vec<u8> {
        let address = Address { selector: code(selector), scope, element: 0 };
        let mut size = 0u32;
        // SAFETY: the address and the size are valid for the call.
        if unsafe { AudioObjectGetPropertyDataSize(object, &address, 0, ptr::null(), &mut size) } != 0 {
            return Vec::new();
        }
        let mut data = vec![0u8; size as usize];
        // SAFETY: `data` has room for `size` bytes.
        if unsafe { AudioObjectGetPropertyData(object, &address, 0, ptr::null(), &mut size, data.as_mut_ptr().cast()) } != 0 {
            return Vec::new();
        }
        data.truncate(size as usize);
        data
    }

    /// A property that is one string.
    pub fn text(object: u32, selector: &[u8; 4]) -> Option<String> {
        let address = Address { selector: code(selector), scope: GLOBAL, element: 0 };
        let mut value: CFStringRef = ptr::null();
        let mut size = size_of::<CFStringRef>() as u32;
        // SAFETY: the property is one CFStringRef, which the caller owns.
        let status = unsafe {
            AudioObjectGetPropertyData(object, &address, 0, ptr::null(), &mut size, (&mut value as *mut CFStringRef).cast())
        };
        if status != 0 || value.is_null() {
            return None;
        }
        // SAFETY: a string the caller owns (see above).
        Some(unsafe { CFString::wrap_under_create_rule(value) }.to_string())
    }
}

/// The sound outputs of this Mac, in CoreAudio's order.
#[cfg(target_os = "macos")]
pub fn devices() -> Vec<AudioDevice> {
    outputs().into_iter().map(|(_, device)| device).collect()
}

/// The outputs with CoreAudio's number of each. A device with no output
/// stream is a microphone.
#[cfg(target_os = "macos")]
fn outputs() -> Vec<(u32, AudioDevice)> {
    hal::ids(hal::SYSTEM, b"dev#", hal::GLOBAL)
        .into_iter()
        .filter(|id| !hal::ids(*id, b"stm#", hal::OUTPUT).is_empty())
        .filter_map(|id| {
            let uid = hal::text(id, b"uid ")?;
            let name = hal::text(id, b"lnam").unwrap_or_else(|| uid.clone());
            Some((id, AudioDevice { uid, name }))
        })
        .collect()
}

/// True when the output takes Dolby or DTS as it is: one of its streams
/// has an encoded format (an HDMI or optical port with a receiver behind
/// it). `None` asks about the output of the system.
///
/// mpv is asked for passthrough only then. Its own fallback to decoded
/// sound did not hold with mpv 0.41: at the start of a file the player
/// stayed at 0 with no output (2026-12-06, E-AC-3 into a stereo device).
#[cfg(target_os = "macos")]
pub fn takes_encoded(uid: Option<&str>) -> bool {
    let device = match uid {
        Some(uid) => outputs().into_iter().find(|(_, device)| device.uid == uid).map(|(id, _)| id),
        None => hal::ids(hal::SYSTEM, b"dOut", hal::GLOBAL).first().copied(),
    };
    let Some(device) = device else { return false };
    hal::ids(device, b"stm#", hal::OUTPUT).into_iter().any(|stream| {
        // A list of AudioStreamRangedDescription: 56 bytes each, the
        // format id after the sample rate.
        hal::bytes(stream, b"pft#", hal::GLOBAL)
            .chunks_exact(56)
            .any(|format| is_encoded(u32::from_ne_bytes([format[8], format[9], format[10], format[11]])))
    })
}

/// The format ids mpv's exclusive CoreAudio output takes for passthrough
/// (`ca_formatid_is_compressed` of audio/out/ao_coreaudio_utils.c).
pub fn is_encoded(format: u32) -> bool {
    [b"IAC3", b"iac3", b"cac3", b"ac-3"].iter().any(|id| u32::from_be_bytes(**id) == format)
}

#[cfg(not(target_os = "macos"))]
pub fn devices() -> Vec<AudioDevice> {
    Vec::new()
}

#[cfg(not(target_os = "macos"))]
pub fn takes_encoded(_uid: Option<&str>) -> bool {
    false
}

impl Bloom {
    /// Dolby and DTS go to the output as they are.
    pub fn audio_passthrough(&self) -> bool {
        self.config.audio_passthrough.unwrap_or(false)
    }

    /// The choice in the words of the settings.
    pub fn audio_output_label(&self) -> String {
        match &self.config.audio_device {
            None => "System default".to_string(),
            Some(device) if devices().iter().any(|d| d.uid == device.uid) => device.name.clone(),
            Some(device) => format!("{} (not connected)", device.name),
        }
    }

    /// Gives the player the output and the passthrough of the settings.
    /// Before a play too: a device that was away may be back, and one
    /// that went away must not be named.
    pub fn audio_output_apply(&self) {
        let device = device_option(self.config.audio_device.as_ref(), &devices());
        // Passthrough only into an output that takes it (`takes_encoded`).
        let uid = device.strip_prefix("coreaudio/");
        let passthrough = self.audio_passthrough() && takes_encoded(uid);
        self.player.set_property("audio-device", &device);
        self.player.set_property("audio-spdif", spdif_option(passthrough));
    }

    pub fn set_audio_output(&mut self, device: Option<AudioDevice>, cx: &mut Context<Self>) {
        self.config.audio_device = device;
        self.save_config(cx);
        self.audio_output_apply();
        cx.notify();
    }

    pub fn toggle_audio_passthrough(&mut self, cx: &mut Context<Self>) {
        self.config.audio_passthrough = Some(!self.audio_passthrough());
        self.save_config(cx);
        self.audio_output_apply();
        cx.notify();
    }

    /// `audio-output [device <uid>|default] [passthrough on|off]`: the two
    /// settings, then the devices and what mpv plays through.
    pub fn audio_output_debug(&mut self, rest: &str, cx: &mut Context<Self>) -> String {
        let present = devices();
        match rest.split_once(' ').unwrap_or((rest, "")) {
            ("default", _) => self.set_audio_output(None, cx),
            ("device", uid) => match present.iter().find(|d| d.uid == uid) {
                Some(device) => self.set_audio_output(Some(device.clone()), cx),
                None => return format!("error: no output with the id {uid:?}"),
            },
            ("passthrough", on) if (on == "on") != self.audio_passthrough() && matches!(on, "on" | "off") => {
                self.toggle_audio_passthrough(cx)
            }
            _ => {}
        }
        let probe = |name: &str| self.player.probe(name).unwrap_or_else(|| "-".into());
        format!(
            "audio-output choice={:?} label={:?} passthrough={} mpv: device={} ao={} format={} spdif={:?}\n{}",
            self.config.audio_device.as_ref().map(|d| d.uid.as_str()),
            self.audio_output_label(),
            self.audio_passthrough(),
            probe("audio-device"),
            probe("current-ao"),
            probe("audio-out-params/format"),
            probe("audio-spdif"),
            present
                .iter()
                .map(|d| format!(" {} = {:?} encoded={}", d.uid, d.name, takes_encoded(Some(&d.uid))))
                .chain([format!(" system default encoded={}", takes_encoded(None))])
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(uid: &str) -> AudioDevice {
        AudioDevice { uid: uid.into(), name: uid.to_uppercase() }
    }

    /// A device that is away is not named to mpv: the sound goes to the
    /// output of the system until the device is back.
    #[test]
    fn a_device_that_is_away_gives_the_output_of_the_system() {
        let present = [device("speakers"), device("hdmi")];
        assert_eq!(device_option(None, &present), "auto");
        assert_eq!(device_option(Some(&device("hdmi")), &present), "coreaudio/hdmi");
        assert_eq!(device_option(Some(&device("headphones")), &present), "auto");
        assert_eq!(device_option(Some(&device("hdmi")), &[]), "auto");
    }

    #[test]
    fn passthrough_names_the_codecs_a_receiver_decodes() {
        assert_eq!(spdif_option(false), "");
        assert_eq!(spdif_option(true), "ac3,eac3,dts,dts-hd,truehd");
    }

    #[test]
    fn an_encoded_format_is_one_mpv_passes_through() {
        assert!(is_encoded(u32::from_be_bytes(*b"cac3")));
        assert!(is_encoded(u32::from_be_bytes(*b"ac-3")));
        assert!(!is_encoded(u32::from_be_bytes(*b"lpcm")));
        // An output that is not there takes nothing.
        assert!(!takes_encoded(Some("no such output")));
    }

    /// The list of this Mac reads without a failure, and each output has
    /// an id. A build machine may have no output at all.
    #[test]
    fn the_outputs_of_this_mac_have_ids() {
        for output in devices() {
            assert!(!output.uid.is_empty(), "{output:?}");
        }
    }
}
