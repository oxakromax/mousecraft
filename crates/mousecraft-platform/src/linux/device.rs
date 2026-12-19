//! Device discovery and I/O, behind small traits so the backend loop can be tested
//! with fakes. Metadata comes from sysfs and the udev database, which need no access to
//! the event nodes; a node is only opened once it is going to be grabbed.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use evdev::raw_stream::RawDevice;
use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, InputEvent, InputId, KeyCode, MiscCode, PropType,
    RelativeAxisCode, UinputAbsSetup,
};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

use super::translate::{
    DeviceTraits, EXTRA_BUTTONS, POINTER_BUTTONS, VIRTUAL_PREFIX, WHEEL_AXES, all_evdev_keys,
    clone_name, is_own_virtual_name,
};
use crate::DeviceDescriptor;

const INPUT_DIR: &str = "/dev/input";
const SYS_INPUT: &str = "/sys/class/input";
const VIRTUAL_SYSFS: &str = "/sys/devices/virtual/input/";

/// A virtual output device.
pub(super) trait OutputSink {
    fn emit(&mut self, events: &[InputEvent]) -> io::Result<()>;
}

/// An opened input device that may be grabbed.
pub(super) trait Source {
    /// Descriptor to poll for readability.
    fn poll_fd(&self) -> Option<BorrowedFd<'_>>;
    /// Raw events, including SYN_DROPPED. Fails with `WouldBlock` when drained.
    fn read(&mut self) -> io::Result<Vec<InputEvent>>;
    fn keys_down(&self) -> io::Result<Vec<u16>>;
    fn grab(&mut self) -> io::Result<()>;
    fn ungrab(&mut self) -> io::Result<()>;
    /// Whether the vertical and horizontal wheels report hi-res events.
    fn hi_res(&self) -> [bool; 2];
    fn create_clone(&self, name: &str) -> io::Result<Box<dyn OutputSink>>;
}

/// The operating system as seen by the backend loop.
pub(super) trait Host {
    fn enumerate(&mut self) -> Vec<Candidate>;
    fn open(&mut self, path: &Path) -> io::Result<Box<dyn Source>>;
    fn create_keyboard(&mut self) -> io::Result<Box<dyn OutputSink>>;
    /// Whether an existing node belongs to one of our virtual devices.
    fn is_own_node(&self, path: &Path) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct DeviceIdentity {
    pub rdev: u64,
    pub ino: u64,
}

#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub path: PathBuf,
    pub identity: DeviceIdentity,
    pub desc: DeviceDescriptor,
    pub traits: DeviceTraits,
    /// Under `/sys/devices/virtual/input` (uinput devices, other remappers).
    pub is_virtual: bool,
    /// The udev database entry exists, so udev is done with the node.
    pub udev_ready: bool,
}

/// What a source device supports.
#[derive(Debug, Clone, Default)]
pub(super) struct SourceCaps {
    pub keys: Vec<KeyCode>,
    pub rel: Vec<RelativeAxisCode>,
    pub abs: Vec<(AbsoluteAxisCode, AbsInfo)>,
    pub props: Vec<PropType>,
    pub msc: Vec<MiscCode>,
}

/// Everything needed to build the uinput clone of a source.
#[derive(Debug)]
pub(super) struct CloneSpec {
    pub name: String,
    pub caps: SourceCaps,
}

/// The clone has every capability of the source plus everything a mouse needs: all
/// pointer buttons, wheels and motion axes. A key node's clone can then carry any
/// output when no mouse is grabbed.
pub(super) fn clone_spec(source_name: &str, mut caps: SourceCaps) -> CloneSpec {
    for key in POINTER_BUTTONS.into_iter().chain(EXTRA_BUTTONS) {
        if !caps.keys.contains(&key) {
            caps.keys.push(key);
        }
    }
    let motion = [RelativeAxisCode::REL_X, RelativeAxisCode::REL_Y];
    for axis in WHEEL_AXES.into_iter().chain(motion) {
        if !caps.rel.contains(&axis) {
            caps.rel.push(axis);
        }
    }
    CloneSpec {
        name: clone_name(source_name),
        caps,
    }
}

fn build_clone(spec: &CloneSpec, id: InputId) -> io::Result<VirtualDevice> {
    let caps = &spec.caps;
    let keys: AttributeSet<KeyCode> = caps.keys.iter().collect();
    let rel: AttributeSet<RelativeAxisCode> = caps.rel.iter().collect();
    let mut builder = VirtualDevice::builder()?
        .name(&spec.name)
        .input_id(id)
        .with_keys(&keys)?
        .with_relative_axes(&rel)?;
    for (code, info) in &caps.abs {
        builder = builder.with_absolute_axis(&UinputAbsSetup::new(*code, *info))?;
    }
    if !caps.props.is_empty() {
        builder = builder.with_properties(&caps.props.iter().collect::<AttributeSet<_>>())?;
    }
    if !caps.msc.is_empty() {
        builder = builder.with_msc(&caps.msc.iter().collect::<AttributeSet<_>>())?;
    }
    builder.build()
}

struct UinputSink(VirtualDevice);

impl OutputSink for UinputSink {
    fn emit(&mut self, events: &[InputEvent]) -> io::Result<()> {
        self.0.emit(events)
    }
}

struct EvdevSource(RawDevice);

impl Source for EvdevSource {
    fn poll_fd(&self) -> Option<BorrowedFd<'_>> {
        Some(self.0.as_fd())
    }

    fn read(&mut self) -> io::Result<Vec<InputEvent>> {
        Ok(self.0.fetch_events()?.collect())
    }

    fn keys_down(&self) -> io::Result<Vec<u16>> {
        Ok(self.0.get_key_state()?.iter().map(|key| key.0).collect())
    }

    fn grab(&mut self) -> io::Result<()> {
        self.0.grab()
    }

    fn ungrab(&mut self) -> io::Result<()> {
        self.0.ungrab()
    }

    fn hi_res(&self) -> [bool; 2] {
        let axes = self.0.supported_relative_axes();
        [
            axes.is_some_and(|axes| axes.contains(RelativeAxisCode::REL_WHEEL_HI_RES)),
            axes.is_some_and(|axes| axes.contains(RelativeAxisCode::REL_HWHEEL_HI_RES)),
        ]
    }

    fn create_clone(&self, name: &str) -> io::Result<Box<dyn OutputSink>> {
        let dev = &self.0;
        let abs = if dev.supported_absolute_axes().is_some() {
            dev.get_absinfo()?.collect()
        } else {
            Vec::new()
        };
        let caps = SourceCaps {
            keys: dev
                .supported_keys()
                .into_iter()
                .flat_map(|s| s.iter())
                .collect(),
            rel: dev
                .supported_relative_axes()
                .into_iter()
                .flat_map(|s| s.iter())
                .collect(),
            abs,
            props: dev.properties().iter().collect(),
            msc: dev
                .misc_properties()
                .into_iter()
                .flat_map(|s| s.iter())
                .collect(),
        };
        let clone = build_clone(&clone_spec(name, caps), dev.input_id())?;
        Ok(Box::new(UinputSink(clone)))
    }
}

pub(super) struct SystemHost;

impl Host for SystemHost {
    fn enumerate(&mut self) -> Vec<Candidate> {
        let Ok(entries) = std::fs::read_dir(INPUT_DIR) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| event_number(&entry.path()).is_some())
            .map(|entry| entry.path())
            .collect();
        paths.sort_by_key(|path| event_number(path));
        paths.iter().filter_map(|path| candidate(path)).collect()
    }

    fn open(&mut self, path: &Path) -> io::Result<Box<dyn Source>> {
        let device = RawDevice::open(path)?;
        let flags = fcntl_getfl(&device)?;
        fcntl_setfl(&device, flags | OFlags::NONBLOCK)?;
        Ok(Box::new(EvdevSource(device)))
    }

    fn create_keyboard(&mut self) -> io::Result<Box<dyn OutputSink>> {
        let keys: AttributeSet<KeyCode> = all_evdev_keys().iter().collect();
        let name = format!("{VIRTUAL_PREFIX} keyboard");
        let keyboard = VirtualDevice::builder()?
            .name(&name)
            .with_keys(&keys)?
            .build()?;
        Ok(Box::new(UinputSink(keyboard)))
    }

    fn is_own_node(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|node| read_trimmed(&Path::new(SYS_INPUT).join(node).join("device/name")))
            .is_some_and(|name| is_own_virtual_name(&name))
    }
}

fn event_number(path: &Path) -> Option<u32> {
    path.file_name()?
        .to_str()?
        .strip_prefix("event")?
        .parse()
        .ok()
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
}

pub(super) fn node_identity(path: &Path) -> Option<DeviceIdentity> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(DeviceIdentity {
        rdev: metadata.rdev(),
        ino: metadata.ino(),
    })
}

fn candidate(path: &Path) -> Option<Candidate> {
    let identity = node_identity(path)?;
    let node = Path::new(SYS_INPUT).join(path.file_name()?);
    let dir = node.join("device");
    let name = read_trimmed(&dir.join("name"))?;
    let read = |file: &str| read_trimmed(&dir.join(file)).unwrap_or_default();
    let hex = |file: &str| u16::from_str_radix(&read(file), 16).unwrap_or(0);
    let major = rustix::fs::major(identity.rdev);
    let minor = rustix::fs::minor(identity.rdev);
    let udev = std::fs::read_to_string(format!("/run/udev/data/c{major}:{minor}")).ok();
    let caps = SysfsCaps {
        keys: read("capabilities/key"),
        rel: read("capabilities/rel"),
        abs: read("capabilities/abs"),
        props: read("properties"),
    };
    let is_virtual = std::fs::canonicalize(&node)
        .is_ok_and(|real| real.to_string_lossy().starts_with(VIRTUAL_SYSFS));
    let has_button =
        (KeyCode::BTN_LEFT.0..=KeyCode::BTN_TASK.0).any(|bit| bitmap_has(&caps.keys, bit));
    let has_wheel = WHEEL_AXES.iter().any(|axis| bitmap_has(&caps.rel, axis.0));
    Some(Candidate {
        path: path.to_path_buf(),
        identity,
        desc: DeviceDescriptor {
            name,
            path: path.to_string_lossy().into_owned(),
            vendor_id: hex("id/vendor"),
            product_id: hex("id/product"),
            is_pointer: has_button || has_wheel,
            is_key_node: false,
        },
        traits: sysfs_traits(&caps, udev.as_deref().unwrap_or_default()),
        is_virtual,
        udev_ready: udev.is_some(),
    })
}

/// The bitmap files of `/sys/class/input/eventN/device`.
#[derive(Debug, Default)]
struct SysfsCaps {
    keys: String,
    rel: String,
    abs: String,
    props: String,
}

fn sysfs_traits(caps: &SysfsCaps, udev: &str) -> DeviceTraits {
    let property = |name: &str| udev.lines().any(|line| line == name);
    let prop = |prop: PropType| bitmap_has(&caps.props, prop.0);
    // ABS_MT_SLOT (0x2f) through ABS_MT_TOOL_Y (0x3d).
    let abs_position = [AbsoluteAxisCode::ABS_X.0, AbsoluteAxisCode::ABS_Y.0]
        .into_iter()
        .chain(AbsoluteAxisCode::ABS_MT_SLOT.0..=AbsoluteAxisCode::ABS_MT_TOOL_Y.0)
        .any(|bit| bitmap_has(&caps.abs, bit));
    DeviceTraits {
        udev_mouse: property("E:ID_INPUT_MOUSE=1"),
        udev_keyboard: property("E:ID_INPUT_KEYBOARD=1"),
        allowed_combined: property("E:MOUSECRAFT_MOUSE=1"),
        mouse_keys: property("E:MOUSECRAFT_MOUSE_KEYS=1"),
        relative_pointer: bitmap_has(&caps.rel, RelativeAxisCode::REL_X.0)
            && bitmap_has(&caps.rel, RelativeAxisCode::REL_Y.0)
            && bitmap_has(&caps.keys, KeyCode::BTN_LEFT.0),
        abs_position,
        direct: prop(PropType::DIRECT),
        buttonpad: prop(PropType::BUTTONPAD),
        semi_mt: prop(PropType::SEMI_MT),
        top_button_pad: prop(PropType::TOPBUTTONPAD),
    }
}

/// Bit test on a sysfs bitmap: space separated native-word hex, highest word first.
fn bitmap_has(text: &str, bit: u16) -> bool {
    let word_bits = usize::BITS as usize;
    text.split_whitespace()
        .rev()
        .nth(usize::from(bit) / word_bits)
        .and_then(|word| u64::from_str_radix(word, 16).ok())
        .is_some_and(|word| (word >> (usize::from(bit) % word_bits)) & 1 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::translate::{Eligibility, device_eligibility};

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn wireless_combined_mouse_with_volume_axis_is_eligible_only_when_listed() {
        // The sysfs bitmaps of a Logitech G703 behind its LIGHTSPEED receiver.
        let caps = SysfsCaps {
            keys: "3f00733fff 0 0 483ffff17aff32d bfd4444600000000 ffff0001 130ff38b17d007 \
                   ffff7bfad9415fff ffbeffdfffefffff fffffffffffffffe"
                .into(),
            rel: "1943".into(),
            abs: "100000000".into(),
            props: "0".into(),
        };
        let mut udev = String::from("E:ID_INPUT_MOUSE=1\nE:ID_INPUT_KEYBOARD=1\n");
        assert_eq!(
            device_eligibility(sysfs_traits(&caps, &udev)),
            Eligibility::CombinedNotAllowed
        );
        udev.push_str("E:MOUSECRAFT_MOUSE=1\n");
        assert_eq!(
            device_eligibility(sysfs_traits(&caps, &udev)),
            Eligibility::Eligible
        );
        for abs in ["1", "2", "800000000000", "2000000000000000"] {
            let caps = SysfsCaps {
                abs: abs.into(),
                keys: caps.keys.clone(),
                rel: caps.rel.clone(),
                props: caps.props.clone(),
            };
            assert_eq!(
                device_eligibility(sysfs_traits(&caps, &udev)),
                Eligibility::NotAMouse,
                "abs={abs}"
            );
        }
    }

    #[test]
    fn clone_copies_capabilities_and_properties() {
        let info = AbsInfo::new(3, 0, 255, 0, 0, 0);
        let spec = clone_spec(
            "Mouse",
            SourceCaps {
                keys: vec![KeyCode::BTN_LEFT, KeyCode::KEY_A],
                rel: vec![RelativeAxisCode::REL_X],
                abs: vec![(AbsoluteAxisCode::ABS_VOLUME, info)],
                props: vec![PropType::POINTING_STICK],
                msc: vec![MiscCode::MSC_SCAN],
            },
        );
        assert_eq!(spec.name, "mousecraft: Mouse");
        assert_eq!(spec.caps.props, [PropType::POINTING_STICK]);
        assert_eq!(spec.caps.abs, [(AbsoluteAxisCode::ABS_VOLUME, info)]);
        assert_eq!(spec.caps.msc, [MiscCode::MSC_SCAN]);
        assert!(spec.caps.keys.contains(&KeyCode::KEY_A));
        assert!(spec.caps.keys.contains(&KeyCode::BTN_TASK));
        assert!(spec.caps.rel.contains(&RelativeAxisCode::REL_HWHEEL_HI_RES));
        assert!(spec.caps.rel.contains(&RelativeAxisCode::REL_Y));
    }

    #[test]
    fn identity_distinguishes_inodes_with_the_same_device_number() {
        let dir = std::env::temp_dir().join(format!("mousecraft-identity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), "").unwrap();
        std::fs::write(dir.join("b"), "").unwrap();
        let a = node_identity(&dir.join("a")).unwrap();
        let b = node_identity(&dir.join("b")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(a.rdev, b.rdev);
        assert_ne!(a, b);
    }
}
