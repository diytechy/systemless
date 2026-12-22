//! Reads a DualShock 4 on Windows, where XInput reports only Xbox controllers.

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use systemless::controller_router::PadState;
use windows::core::PCWSTR;
use windows::Win32::Devices::{
    DeviceAndDriverInstallation::{
        CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_SUCCESS,
    },
    HumanInterfaceDevice::{
        HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetPreparsedData, HidP_GetCaps,
        GUID_DEVINTERFACE_HID, HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS,
        PHIDP_PREPARSED_DATA,
    },
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
use windows::Win32::UI::Input::XboxController::XINPUT_GAMEPAD_TRIGGER_THRESHOLD;

const SONY: u16 = 0x054c;
/// Both DualShock 4 models and Sony's USB wireless adapter. A virtual pad has
/// the first model's id.
const PRODUCTS: [u16; 3] = [0x05c4, 0x09cc, 0x0ba0];
const SEARCH_INTERVAL: Duration = Duration::from_secs(1);

type Latest = Mutex<Option<PadState>>;

/// The first DualShock 4 found, read on a thread of its own because a pad that
/// lies still may send nothing for minutes.
pub(super) struct DualShock(Arc<Latest>);

impl DualShock {
    pub fn start() -> Self {
        let latest = Arc::new(Latest::default());
        let reader = Arc::downgrade(&latest);
        let started = std::thread::Builder::new()
            .name("dualshock".into())
            .spawn(move || {
                while reader.strong_count() > 0 {
                    if let Some((pad, report_length)) = open_first() {
                        follow(pad, report_length, &reader);
                    }
                    std::thread::sleep(SEARCH_INTERVAL);
                }
            });
        if let Err(error) = started {
            eprintln!("[SYSTEMLESS] DualShock 4 reader did not start: {error}");
        }
        Self(latest)
    }

    /// The pad as it last reported, or `None` while none is connected.
    pub fn sample(&self) -> Option<PadState> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Keeps `latest` current until the pad goes or nobody wants it any more.
fn follow(mut pad: impl Read, report_length: usize, latest: &Weak<Latest>) {
    // Windows fills a longer buffer with several reports, and refuses a shorter.
    let mut report = vec![0; report_length];
    let store = |state| match latest.upgrade() {
        Some(latest) => {
            *latest.lock().unwrap_or_else(PoisonError::into_inner) = state;
            true
        }
        None => false,
    };
    while let Ok(length @ 1..) = pad.read(&mut report) {
        if let Some(state) = decode(&report[..length]) {
            if !store(Some(state)) {
                return;
            }
        }
    }
    store(None);
}

/// The pad, and the length of the reports it is read in.
fn open_first() -> Option<(File, usize)> {
    hid_paths().into_iter().find_map(|path| {
        // Other programs keep reading the pad. Keyboards, mice and pads hidden
        // from this program refuse to open.
        let pad = OpenOptions::new()
            .read(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .open(path)
            .ok()?;
        let handle = HANDLE(pad.as_raw_handle() as _);
        let mut ids = HIDD_ATTRIBUTES {
            Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        let known = unsafe { HidD_GetAttributes(handle, &mut ids) }.as_bool()
            && ids.VendorID == SONY
            && PRODUCTS.contains(&ids.ProductID);
        if !known {
            return None;
        }
        report_length(handle).map(|length| (pad, length))
    })
}

fn report_length(pad: HANDLE) -> Option<usize> {
    let mut description = PHIDP_PREPARSED_DATA::default();
    let mut caps = HIDP_CAPS::default();
    unsafe {
        if !HidD_GetPreparsedData(pad, &mut description).as_bool() {
            return None;
        }
        let status = HidP_GetCaps(description, &mut caps);
        HidD_FreePreparsedData(description);
        (status == HIDP_STATUS_SUCCESS).then_some(usize::from(caps.InputReportByteLength))
    }
}

/// The connected HID devices whose path names Sony, so that no other device is
/// opened.
fn hid_paths() -> Vec<String> {
    let mut length = 0;
    let mut paths = Vec::<u16>::new();
    unsafe {
        if CM_Get_Device_Interface_List_SizeW(
            &mut length,
            &GUID_DEVINTERFACE_HID,
            PCWSTR::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        ) == CR_SUCCESS
        {
            paths.resize(length as usize, 0);
            if CM_Get_Device_Interface_ListW(
                &GUID_DEVINTERFACE_HID,
                PCWSTR::null(),
                &mut paths,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            ) != CR_SUCCESS
            {
                paths.clear();
            }
        }
    }
    paths
        .split(|&unit| unit == 0)
        .map(String::from_utf16_lossy)
        .filter(|path| path.to_ascii_lowercase().contains("054c"))
        .collect()
}

/// Reads one input report: the one a pad sends over USB, the short one it sends
/// over Bluetooth until a program asks for more, or the full Bluetooth one.
/// Buttons take the places of the standard gamepad mapping, and like the Xbox
/// reader this leaves out those the couch launcher keeps for itself.
fn decode(report: &[u8]) -> Option<PadState> {
    let start = match report.first()? {
        0x01 => 1,
        0x11 => 3,
        _ => return None,
    };
    let &[left_x, left_y, right_x, right_y, face, other, _, _, right_trigger] =
        report.get(start..)?.first_chunk::<9>()?;
    let mut buttons = [false; 17];
    for (index, held) in [
        (0, face & 0x20 != 0),  // Cross
        (1, face & 0x40 != 0),  // Circle
        (2, face & 0x10 != 0),  // Square
        (3, face & 0x80 != 0),  // Triangle
        (5, other & 0x02 != 0), // R1
        (
            7,
            u16::from(right_trigger) > XINPUT_GAMEPAD_TRIGGER_THRESHOLD.0,
        ),
        (9, other & 0x20 != 0),  // Options
        (10, other & 0x40 != 0), // L3
        (11, other & 0x80 != 0), // R3
        // The D-pad is a compass that counts clockwise from up; 8 is released.
        (12, matches!(face & 0x0f, 7 | 0 | 1)),
        (13, matches!(face & 0x0f, 3..=5)),
        (14, matches!(face & 0x0f, 5..=7)),
        (15, matches!(face & 0x0f, 1..=3)),
    ] {
        buttons[index] = held;
    }
    let axis = |value: u8| ((f32::from(value) - 128.0) / 127.0).max(-1.0);
    Some(PadState {
        buttons,
        left: [axis(left_x), axis(left_y)],
        right: [axis(right_x), axis(right_y)],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STILL: [u8; 9] = [128, 128, 128, 128, 8, 0, 0, 0, 0];

    fn usb(body: [u8; 9]) -> Vec<u8> {
        let mut report = vec![0; 64];
        report[0] = 0x01;
        report[1..10].copy_from_slice(&body);
        report
    }

    fn held(body: [u8; 9]) -> Vec<usize> {
        let pad = decode(&usb(body)).unwrap();
        (0..17).filter(|&index| pad.buttons[index]).collect()
    }

    fn with(at: usize, value: u8) -> [u8; 9] {
        let mut body = STILL;
        body[at] = value;
        body
    }

    #[test]
    fn a_pad_that_lies_still_holds_nothing() {
        let pad = decode(&usb(STILL)).unwrap();
        assert_eq!(pad.buttons, [false; 17]);
        assert_eq!((pad.left, pad.right), ([0.0; 2], [0.0; 2]));
    }

    #[test]
    fn each_button_takes_its_place_in_the_standard_mapping() {
        for (at, value, index) in [
            (4, 0x28, 0),
            (4, 0x48, 1),
            (4, 0x18, 2),
            (4, 0x88, 3),
            (5, 0x02, 5),
            (5, 0x20, 9),
            (5, 0x40, 10),
            (5, 0x80, 11),
            (8, 255, 7),
        ] {
            assert_eq!(held(with(at, value)), [index], "byte {at} = {value:#x}");
        }
        // L1, L2 and Share stay with the launcher; PS and the touchpad click
        // are in the byte after them.
        assert!(held(with(5, 0x01 | 0x04 | 0x10)).is_empty());
        assert!(held(with(6, 0x03)).is_empty());
        assert!(held(with(7, 255)).is_empty());
        // R2 counts from the same depth as an Xbox pad's.
        assert!(held(with(8, 30)).is_empty());
        assert_eq!(held(with(8, 31)), [7]);
    }

    #[test]
    fn the_dpad_turns_clockwise_from_up_and_diagonals_hold_two() {
        let directions: [&[usize]; 9] = [
            &[12],
            &[12, 15],
            &[15],
            &[13, 15],
            &[13],
            &[13, 14],
            &[14],
            &[12, 14],
            &[],
        ];
        for (hat, expected) in directions.into_iter().enumerate() {
            assert_eq!(held(with(4, hat as u8)), expected, "hat {hat}");
        }
    }

    #[test]
    fn sticks_reach_both_ends_with_up_and_left_negative() {
        let pad = decode(&usb([0, 0, 255, 255, 8, 0, 0, 0, 0])).unwrap();
        assert_eq!((pad.left, pad.right), ([-1.0; 2], [1.0; 2]));
    }

    #[test]
    fn bluetooth_reports_say_the_same_as_usb_ones() {
        let body = [0, 255, 128, 64, 0x22, 0x20, 0, 0, 200];
        let expected = decode(&usb(body)).unwrap();
        let short = [&[0x01][..], &body].concat();
        let mut full = [&[0x11, 0xc0, 0x00][..], &body].concat();
        full.resize(547, 0);
        for report in [short, full] {
            let pad = decode(&report).unwrap();
            assert_eq!(pad.buttons, expected.buttons);
            assert_eq!((pad.left, pad.right), (expected.left, expected.right));
        }
    }

    #[test]
    fn other_and_cut_off_reports_are_passed_over() {
        assert!(decode(&[]).is_none());
        assert!(decode(&usb(STILL)[..9]).is_none());
        let mut other = usb(STILL);
        other[0] = 0x05;
        assert!(decode(&other).is_none());
    }

    /// Hands out one report per read, then fails as a pad that is unplugged.
    struct Reports(Vec<Vec<u8>>, Arc<Latest>, Vec<bool>);

    impl Read for &mut Reports {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            assert_eq!(buffer.len(), 64, "room for one report and no more");
            let seen = self.1.lock().unwrap().is_some_and(|pad| pad.buttons[0]);
            self.2.push(seen);
            if self.0.is_empty() {
                return Err(std::io::ErrorKind::NotConnected.into());
            }
            let report = self.0.remove(0);
            buffer[..report.len()].copy_from_slice(&report);
            Ok(report.len())
        }
    }

    #[test]
    fn a_press_is_held_until_let_go_and_a_pad_that_goes_holds_nothing() {
        let latest = Arc::new(Latest::default());
        let cross = usb(with(4, 0x28));
        let mut unknown = cross.clone();
        unknown[0] = 0x05;
        let mut pad = Reports(
            vec![cross.clone(), unknown, usb(STILL), cross],
            latest.clone(),
            vec![],
        );
        follow(&mut pad, 64, &Arc::downgrade(&latest));
        assert_eq!(pad.2, [false, true, true, false, true]);
        assert!(latest.lock().unwrap().is_none());
    }

    #[test]
    fn the_reader_stops_when_nobody_wants_it() {
        let latest = Arc::new(Latest::default());
        let gone = Arc::downgrade(&Arc::new(Latest::default()));
        let mut pad = Reports(vec![usb(STILL); 3], latest, vec![]);
        follow(&mut pad, 64, &gone);
        assert_eq!(pad.2.len(), 1);
    }

    /// Needs a DualShock 4, real or virtual, whose Cross button is pressed
    /// within 20 seconds.
    #[test]
    #[ignore = "needs a DualShock 4"]
    fn a_connected_pad_is_found_and_its_cross_seen() {
        let reader = DualShock::start();
        let mut found = false;
        for _ in 0..2000 {
            std::thread::sleep(Duration::from_millis(10));
            if let Some(pad) = reader.sample() {
                found = true;
                if pad.buttons[0] {
                    return;
                }
            }
        }
        panic!("found a pad: {found}; its Cross was not seen");
    }
}
