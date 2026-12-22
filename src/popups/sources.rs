//! Where popups come from. Each source only sends `AppEvent`s; the app
//! decides whether to show them (`popups.*` flags) and how.
//!
//! - Volume / mic: `IAudioEndpointVolumeCallback` on the default render and
//!   capture endpoints, re-bound when the default device changes.
//! - Caps lock: raw keyboard input (`RIDEV_INPUTSINK`) delivered as `WM_INPUT`.
//! - Brightness: `GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS` power notifications.
//! - Bluetooth: `DeviceWatcher`s on connected Classic and LE devices.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};

use windows::Devices::Bluetooth::{BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationUpdate, DeviceWatcher};
use windows::Networking::Connectivity::{NetworkInformation, NetworkStatusChangedEventHandler};
use windows::Foundation::{IReference, TypedEventHandler};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Power::{
    HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
};
use windows::Win32::System::SystemServices::GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL, VK_NUMLOCK};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE,
    RIM_TYPEKEYBOARD, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_WINDOW_HANDLE, PBT_POWERSETTINGCHANGE, RI_KEY_BREAK};
use windows::core::{HSTRING, IInspectable, Interface, PCWSTR, Result, implement};

use crate::events::{AppEvent, EventSender};
use crate::log;

// ---------------------------------------------------------------- audio

#[derive(Default)]
struct DuckTrack {
    last: Option<(f32, bool)>,
    ducked_from: Option<(f32, bool)>,
}

impl DuckTrack {
    /// Decides whether a render volume notification should raise the island HUD.
    /// Programmatic ducking while Ctrl+Win (voice input) is held — and its
    /// matching restore after release — still update the icon/controls silently.
    fn should_popup(&mut self, level: f32, muted: bool, chord_down: bool, chord_recent: bool, vol_key: bool) -> bool {
        let prev = self.last.replace((level, muted));
        if vol_key {
            self.ducked_from = None;
            return true;
        }
        if chord_down {
            if self.ducked_from.is_none() {
                self.ducked_from = prev;
            }
            return false;
        }
        if let Some((orig_level, orig_muted)) = self.ducked_from {
            let restored = (level - orig_level).abs() <= 0.02 && muted == orig_muted;
            if restored || chord_recent {
                if restored {
                    self.ducked_from = None;
                }
                return false;
            }
            self.ducked_from = None;
        } else if chord_recent {
            return false;
        }
        true
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCallback {
    tx: EventSender,
    capture: bool,
    /// Last mute state seen (-1 = unknown) so the mic reports changes only.
    last_muted: AtomicI8,
    duck: Mutex<DuckTrack>,
}

impl IAudioEndpointVolumeCallback_Impl for VolumeCallback_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        // SAFETY: the audio service passes a valid pointer for the call.
        let Some(d) = (unsafe { data.as_ref() }) else { return Ok(()) };
        let muted = d.bMuted.as_bool();
        if self.capture {
            let prev = self.last_muted.swap(muted as i8, Ordering::Relaxed);
            if prev != muted as i8 {
                self.tx.send(AppEvent::MicMuted(muted));
            }
        } else {
            let popup = self.duck.lock().map_or(true, |mut t| {
                t.should_popup(
                    d.fMasterVolume,
                    muted,
                    super::volume_keys::ctrl_win_down(),
                    super::volume_keys::voice_chord_recent(),
                    super::volume_keys::recent_volume_key(),
                )
            });
            self.tx.send(AppEvent::Volume { level: d.fMasterVolume, muted, popup });
        }
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DeviceCallback {
    tx: EventSender,
}

impl IMMNotificationClient_Impl for DeviceCallback_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, role: ERole, _id: &PCWSTR) -> Result<()> {
        // Fires once per role; one is enough. Re-binding happens on the UI
        // thread (registering from inside this callback is not allowed).
        if role == eConsole {
            self.tx.send(AppEvent::AudioDeviceChanged);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

struct Bound {
    endpoint: IAudioEndpointVolume,
    callback: IAudioEndpointVolumeCallback,
}

impl Drop for Bound {
    fn drop(&mut self) {
        unsafe {
            let _ = self.endpoint.UnregisterControlChangeNotify(&self.callback);
        }
    }
}

/// Volume and mic-mute watcher for the default devices.
pub struct AudioWatch {
    tx: EventSender,
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    render: Option<Bound>,
    capture: Option<Bound>,
}

impl AudioWatch {
    pub fn new(tx: EventSender) -> Result<Self> {
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let client: IMMNotificationClient = DeviceCallback { tx: tx.clone() }.into();
            enumerator.RegisterEndpointNotificationCallback(&client)?;
            let mut w = AudioWatch { tx, enumerator, client, render: None, capture: None };
            w.rebind();
            Ok(w)
        }
    }

    /// (Re)binds to the current default render and capture endpoints.
    pub fn rebind(&mut self) {
        self.render = self.bind(eRender, false);
        self.capture = self.bind(eCapture, true);
    }

    fn bind(&self, flow: EDataFlow, capture: bool) -> Option<Bound> {
        unsafe {
            let device = self.enumerator.GetDefaultAudioEndpoint(flow, eConsole).ok()?;
            let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).ok()?;
            let muted = endpoint.GetMute().map(|m| m.as_bool() as i8).unwrap_or(-1);
            let init_level = endpoint.GetMasterVolumeLevelScalar().ok();
            let init_last = init_level.map(|l| (l, muted == 1));
            let callback: IAudioEndpointVolumeCallback = VolumeCallback {
                tx: self.tx.clone(),
                capture,
                last_muted: AtomicI8::new(muted),
                duck: Mutex::new(DuckTrack { last: init_last, ducked_from: None }),
            }
            .into();
            if let Err(e) = endpoint.RegisterControlChangeNotify(&callback) {
                log::debug(&format!("volume notify failed: {e}"));
                return None;
            }
            Some(Bound { endpoint, callback })
        }
    }
}

impl Drop for AudioWatch {
    fn drop(&mut self) {
        self.render = None;
        self.capture = None;
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

// ------------------------------------------------------------ caps lock

/// Asks for keyboard raw input even while another app has focus.
pub fn register_caps_lock(hwnd: HWND) -> Result<()> {
    let dev = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x06, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
    unsafe { RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32) }
}

/// Stops raw keyboard input (caps lock popups turned off).
pub fn unregister_caps_lock() {
    let dev = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x06, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() };
    unsafe {
        let _ = RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32);
    }
}

/// Lock key state reported from `WM_INPUT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockKey {
    Caps(bool),
    Num(bool),
}

/// From `WM_INPUT`: on a Caps Lock or Num Lock key release, the new lock state.
pub fn lock_key_from_raw_input(lparam: LPARAM) -> Option<LockKey> {
    unsafe {
        let mut raw = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let got = GetRawInputData(
            HRAWINPUT(lparam.0 as *mut _),
            RID_INPUT,
            Some(&mut raw as *mut _ as *mut _),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        );
        if got == u32::MAX || raw.header.dwType != RIM_TYPEKEYBOARD.0 {
            return None;
        }
        let kb = raw.data.keyboard;
        if (kb.Flags as u32 & RI_KEY_BREAK) == 0 {
            return None;
        }
        if kb.VKey == VK_CAPITAL.0 {
            Some(LockKey::Caps(GetKeyState(VK_CAPITAL.0 as i32) & 1 == 1))
        } else if kb.VKey == VK_NUMLOCK.0 {
            Some(LockKey::Num(GetKeyState(VK_NUMLOCK.0 as i32) & 1 == 1))
        } else {
            None
        }
    }
}

/// From `WM_INPUT`: on a Caps Lock key release, the new caps lock state.
pub fn caps_lock_from_raw_input(lparam: LPARAM) -> Option<bool> {
    match lock_key_from_raw_input(lparam) {
        Some(LockKey::Caps(on)) => Some(on),
        _ => None,
    }
}

// ----------------------------------------------------------- brightness

/// Registers for brightness changes; Windows sends the current value once
/// right away, which the caller should ignore.
pub fn register_brightness(hwnd: HWND) -> Option<HPOWERNOTIFY> {
    unsafe {
        RegisterPowerSettingNotification(
            HANDLE(hwnd.0),
            &GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
        .ok()
    }
}

pub fn unregister_brightness(h: HPOWERNOTIFY) {
    unsafe {
        let _ = UnregisterPowerSettingNotification(h);
    }
}

/// From `WM_POWERBROADCAST`: the new brightness percentage, if that's what it is.
pub fn brightness_from_broadcast(wparam: WPARAM, lparam: LPARAM) -> Option<u8> {
    if wparam.0 as u32 != PBT_POWERSETTINGCHANGE {
        return None;
    }
    // SAFETY: for PBT_POWERSETTINGCHANGE, lparam points at a POWERBROADCAST_SETTING.
    let s = unsafe { (lparam.0 as *const POWERBROADCAST_SETTING).as_ref()? };
    if s.PowerSetting != GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS || s.DataLength < 4 {
        return None;
    }
    let v = unsafe { std::ptr::read_unaligned(s.Data.as_ptr() as *const u32) };
    Some(v.min(100) as u8)
}

// ------------------------------------------------------------ bluetooth

/// `DEVPKEY_Bluetooth_Battery`, when the device exposes it.
const BATTERY_KEY: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";

/// Watches for Bluetooth devices connecting and going away (Classic and LE).
pub struct BluetoothWatch {
    watchers: Vec<DeviceWatcher>,
}

impl BluetoothWatch {
    pub fn new(tx: EventSender) -> Result<Self> {
        let selectors = [
            BluetoothDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected)?,
            BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected)?,
        ];
        let mut watchers = Vec::new();
        for sel in selectors {
            let props: windows::Foundation::Collections::IIterable<HSTRING> = vec![HSTRING::from(BATTERY_KEY)].into();
            let w = DeviceInformation::CreateWatcherAqsFilterAndAdditionalProperties(&sel, &props)?;
            // Devices already connected at startup arrive before
            // EnumerationCompleted; only later arrivals are "just connected".
            let ready = Arc::new(AtomicBool::new(false));
            // Names by device id: a device going away is known only by its id.
            let names: Arc<Mutex<HashMap<String, String>>> = Arc::default();
            let r = ready.clone();
            w.EnumerationCompleted(&TypedEventHandler::new(move |_, _| {
                r.store(true, Ordering::Relaxed);
                Ok(())
            }))?;
            let (added_tx, known) = (tx.clone(), names.clone());
            let (gone_tx, gone_ready) = (tx.clone(), ready.clone());
            w.Added(&TypedEventHandler::new(move |_, info: windows::core::Ref<DeviceInformation>| {
                let Some(info) = info.as_ref() else { return Ok(()) };
                let name = info.Name().map(|n| n.to_string_lossy()).unwrap_or_default();
                if name.is_empty() {
                    return Ok(());
                }
                if let (Ok(id), Ok(mut m)) = (info.Id(), known.lock()) {
                    m.insert(id.to_string_lossy(), name.clone());
                }
                if ready.load(Ordering::Relaxed) {
                    added_tx.send(AppEvent::BluetoothConnected { name, battery: read_battery(info) });
                }
                Ok(())
            }))?;
            w.Removed(&TypedEventHandler::new(move |_, update: windows::core::Ref<DeviceInformationUpdate>| {
                let Some(id) = update.as_ref().and_then(|u| u.Id().ok()) else { return Ok(()) };
                let name = names.lock().ok().and_then(|mut m| m.remove(&id.to_string_lossy()));
                // Gone while the first list was still coming is no news.
                if let Some(name) = name.filter(|_| gone_ready.load(Ordering::Relaxed)) {
                    gone_tx.send(AppEvent::BluetoothDisconnected { name });
                }
                Ok(())
            }))?;
            w.Start()?;
            watchers.push(w);
        }
        Ok(BluetoothWatch { watchers })
    }
}

fn read_battery(info: &DeviceInformation) -> Option<u8> {
    let v: IInspectable = info.Properties().ok()?.Lookup(&HSTRING::from(BATTERY_KEY)).ok()?;
    let r: IReference<u8> = v.cast().ok()?;
    r.Value().ok()
}

impl Drop for BluetoothWatch {
    fn drop(&mut self) {
        for w in &self.watchers {
            let _ = w.Stop();
        }
    }
}

// ----------------------------------------------------------------- wifi

/// What a change of Wi-Fi network is worth a popup for: the network joined
/// (`true`) or left (`false`). The same network again is nothing.
pub fn wifi_change(before: Option<&str>, now: Option<&str>) -> Option<(String, bool)> {
    match (before, now) {
        (a, Some(b)) if a != Some(b) => Some((b.to_string(), true)),
        (Some(a), None) => Some((a.to_string(), false)),
        _ => None,
    }
}

/// One reading of the Wi-Fi network (`None`: Windows couldn't say) against
/// the `last` one (`None`: none yet). Unknown readings change nothing, and
/// the first is only noted.
pub fn wifi_step(last: &mut Option<Option<String>>, now: Option<Option<String>>) -> Option<(String, bool)> {
    let now = now?;
    let Some(before) = last.replace(now.clone()) else { return None };
    wifi_change(before.as_deref(), now.as_deref())
}

/// The network a reading names: none when not joined, and `unnamed` when
/// Windows won't give the name (Location off for apps).
pub fn wifi_reading(joined: bool, name: Option<String>, unnamed: &str) -> Option<String> {
    joined.then(|| name.filter(|s| !s.is_empty()).unwrap_or_else(|| unnamed.to_string()))
}

/// The Wi-Fi network this PC is on, with or without internet: `Some(None)`
/// when on none or Wi-Fi is off, `None` when there's no Wi-Fi adapter.
/// Asked of the adapter, not the list of networks around: Windows gives no
/// list with Wi-Fi off or Location off (#74).
fn wifi_now() -> Option<Option<String>> {
    let wifi = crate::controls::wifi::Wifi::open()?;
    let joined = wifi.joined();
    let name = if joined { wifi.joined_name() } else { None };
    Some(wifi_reading(joined, name, crate::i18n::tr("Wi-Fi")))
}

/// Watches for Wi-Fi networks joined and left (#74).
pub struct WifiWatch {
    token: i64,
}

impl WifiWatch {
    pub fn new(tx: EventSender) -> Result<Self> {
        let last: Arc<Mutex<Option<Option<String>>>> = Arc::default();
        // What it is on now is no news; read away from the island's thread.
        let first = last.clone();
        crate::net::spawn("wifi-watch", move || {
            if let Ok(mut l) = first.lock() {
                wifi_step(&mut l, wifi_now());
            }
        });
        let handler = NetworkStatusChangedEventHandler::new(move |_| {
            // Read under the lock: Windows says it in bursts, and readings
            // finished out of turn would leave the wrong one last.
            if let Ok(mut l) = last.lock()
                && let Some((name, connected)) = wifi_step(&mut l, wifi_now())
            {
                tx.send(AppEvent::WifiChanged { name, connected });
            }
            Ok(())
        });
        Ok(WifiWatch { token: NetworkInformation::NetworkStatusChanged(&handler)? })
    }
}

impl Drop for WifiWatch {
    fn drop(&mut self) {
        let _ = NetworkInformation::RemoveNetworkStatusChanged(self.token);
    }
}

#[cfg(test)]
mod wifi_tests {
    use super::*;

    #[test]
    fn joining_leaving_or_switching_networks_is_news() {
        // #74, with names made up here.
        assert_eq!(wifi_change(None, Some("Home")), Some(("Home".to_string(), true)));
        assert_eq!(wifi_change(Some("Home"), None), Some(("Home".to_string(), false)));
        assert_eq!(wifi_change(Some("Home"), Some("Cafe")), Some(("Cafe".to_string(), true)));
    }

    #[test]
    fn an_unknown_reading_changes_nothing_and_the_first_is_only_noted() {
        let home = || Some("Home".to_string());
        // Not read yet: the first reading is where it stands, no popup.
        let mut last: Option<Option<String>> = None;
        assert_eq!(wifi_step(&mut last, Some(home())), None);
        assert_eq!(last, Some(home()));
        // Windows couldn't say (roaming, waking): neither news nor a change.
        assert_eq!(wifi_step(&mut last, None), None);
        assert_eq!(last, Some(home()));
        // Then it truly left.
        assert_eq!(wifi_step(&mut last, Some(None)), Some(("Home".to_string(), false)));
        assert_eq!(last, Some(None));
    }

    #[test]
    fn the_same_network_again_is_not() {
        // Windows says the network changed several times for one change.
        assert_eq!(wifi_change(Some("Home"), Some("Home")), None);
        assert_eq!(wifi_change(None, None), None);
    }

    #[test]
    fn wifi_switched_off_and_on_again_says_disconnected_then_connected() {
        // #74: with Wi-Fi off Windows lists no networks at all, but the
        // adapter itself still says it is on none.
        assert_eq!(wifi_reading(false, None, "Wi-Fi"), None);
        assert_eq!(wifi_reading(true, Some("Home".into()), "Wi-Fi"), Some("Home".to_string()));
        let mut last = Some(Some("Home".to_string()));
        let off = wifi_step(&mut last, Some(wifi_reading(false, None, "Wi-Fi")));
        assert_eq!(off, Some(("Home".to_string(), false)));
        let on = wifi_step(&mut last, Some(wifi_reading(true, Some("Home".into()), "Wi-Fi")));
        assert_eq!(on, Some(("Home".to_string(), true)));
    }

    #[test]
    #[ignore = "reads this PC's Wi-Fi; prints yes/no only"]
    fn live_wifi_is_read_from_the_adapter() {
        let Some(w) = crate::controls::wifi::Wifi::open() else { return println!("adapter no") };
        let joined = w.joined();
        println!("adapter yes joined {} named {} list {}", joined, w.joined_name().is_some(), w.networks().is_ok());
    }

    #[test]
    fn a_network_windows_wont_name_is_called_wi_fi() {
        // Windows hides the name when Location is off for apps.
        assert_eq!(wifi_reading(true, None, "Wi-Fi"), Some("Wi-Fi".to_string()));
        assert_eq!(wifi_reading(true, Some(String::new()), "Wi-Fi"), Some("Wi-Fi".to_string()));
    }

    #[test]
    fn ducking_while_voice_chord_is_held_suppresses_popup_and_its_restore() {
        let mut d = DuckTrack { last: Some((0.60, false)), ducked_from: None };
        // Programmatic duck while Ctrl+Win is held stays silent.
        assert!(!d.should_popup(0.15, false, true, true, false));
        // Matching restore after releasing Ctrl+Win stays silent too.
        assert!(!d.should_popup(0.60, false, false, false, false));
        // Subsequent normal user volume change raises the popup again.
        assert!(d.should_popup(0.70, false, false, false, false));
        // Hardware volume keys always raise the popup even during chord.
        assert!(d.should_popup(0.72, false, true, true, true));
    }
}
