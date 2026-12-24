//! `phone.json` (docs/mobile-spec.md 4.5): the switch, the way in, and the connected devices.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::tailscale::HTTPS_PORTS;

pub(super) const FILE: &str = "phone.json";
pub(super) const MAX_DEVICES: usize = 10;
/// The phone port until another one had to be taken.
pub(super) const PHONE_PORT: u16 = 7879;
/// A device not used for this long is no longer connected.
const LIFE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// How often a device's last use is written.
const WRITE_USE_EVERY_MS: u64 = 10 * 60 * 1000;
/// 2026-12-01, before the first version with this file. A clock behind it is wrong (a PC without
/// a battery starts in 1970): devices are not dated by it, or they would all be too old once it
/// is set right.
const CLOCK_FLOOR_MS: i64 = 1_796_083_200_000;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Saved {
    pub enabled: bool,
    pub port: u16,
    pub https_port: u16,
    pub url: Option<String>,
    /// The port of ours the way led to when it was last seen: until it is seen gone.
    pub served_port: Option<u16>,
    /// The app opened the way itself (stage 3).
    pub served_by_app: bool,
    /// Refusing every request since the way was open to the internet.
    pub public_stop: bool,
    /// `url` changed while devices were connected, and none came through the new one yet.
    pub address_changed: bool,
    /// The newest last.
    pub devices: Vec<Device>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            enabled: false,
            port: PHONE_PORT,
            https_port: HTTPS_PORTS[0],
            url: None,
            served_port: None,
            served_by_app: false,
            public_stop: false,
            address_changed: false,
            devices: Vec::new(),
        }
    }
}

/// No `Debug`: the hash is the key of the server check, so whoever has it can pass for this PC.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Device {
    pub id: String,
    pub name: String,
    pub created_ms: i64,
    pub last_used_ms: i64,
    /// The token itself is kept nowhere.
    #[serde(rename = "token_sha256", with = "hex_hash")]
    pub hash: [u8; 32],
    /// `last_used_ms` as last written.
    #[serde(skip)]
    pub written_ms: i64,
}

impl Device {
    pub(super) fn alive(&self, now_ms: i64) -> bool {
        now_ms.saturating_sub(self.last_used_ms) < LIFE_MS
    }

    /// Whether the use is worth writing now.
    pub(super) fn used(&mut self, now_ms: i64) -> bool {
        if now_ms < CLOCK_FLOOR_MS {
            return false;
        }
        self.last_used_ms = now_ms;
        self.written_ms.abs_diff(now_ms) >= WRITE_USE_EVERY_MS
    }
}

mod hex_hash {
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    pub fn serialize<S: Serializer>(hash: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::hex(hash))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(d)?;
        super::unhex(&text).ok_or_else(|| D::Error::custom("not a SHA-256"))
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    let mut out = [0; 32];
    if !is_hex(text, 64) {
        return None;
    }
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// SHA-256 of the token's 64 characters (not of the 32 bytes they stand for). `None`: not a token.
pub(super) fn token_hash(token: &str) -> Option<[u8; 32]> {
    is_hex(token, 64).then(|| Sha256::digest(token.as_bytes()).into())
}

impl Saved {
    /// A last use in the future counts as one now, or its device would outlive every other.
    pub(super) fn mend_clock(&mut self, now_ms: i64) {
        if now_ms < CLOCK_FLOOR_MS {
            return;
        }
        for d in &mut self.devices {
            d.last_used_ms = d.last_used_ms.min(now_ms);
        }
    }

    pub(super) fn full(&self, now_ms: i64) -> bool {
        self.devices.iter().filter(|d| d.alive(now_ms)).count() >= MAX_DEVICES
    }

    /// Only what this file is ever written with. A list that is wrong anywhere is not trusted.
    fn sound(&self) -> bool {
        let ids_differ =
            self.devices.iter().enumerate().all(|(i, d)| self.devices[..i].iter().all(|before| before.id != d.id));
        self.port != 0
            && self.served_port != Some(0)
            && HTTPS_PORTS.contains(&self.https_port)
            && self.url.as_deref().is_none_or(sound_url)
            && ids_differ
            && self.devices.iter().all(|d| is_hex(&d.id, 16))
    }
}

fn sound_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = match rest.split_once(':') {
        Some((host, port)) if HTTPS_PORTS.iter().any(|p| p.to_string() == port) => host,
        Some(_) => return false,
        None => rest,
    };
    super::tailscale::sound_name(host)
}

pub(super) enum Loaded {
    /// There is no file yet.
    Fresh,
    Read(Box<Saved>),
    /// Why, without anything out of the file.
    Unreadable(String),
}

pub(super) fn load(path: &Path) -> Loaded {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Fresh,
        Err(e) => return Loaded::Unreadable(e.to_string()),
    };
    // A list would be taken for the values in order, and an empty one for all the defaults.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Loaded::Unreadable("not an object".into());
    }
    match serde_json::from_slice::<Saved>(&bytes) {
        Ok(mut saved) if saved.sound() => {
            for d in &mut saved.devices {
                d.written_ms = d.last_used_ms;
                d.name = device_name(&d.name);
            }
            Loaded::Read(Box::new(saved))
        }
        Ok(_) => Loaded::Unreadable("a value that can't be".into()),
        // Its own text can quote the file, hashes too.
        Err(e) => Loaded::Unreadable(format!("{:?} error in line {}", e.classify(), e.line())),
    }
}

/// Keeps an unreadable file as `phone.json.bad`, for the next save would write over it.
pub(super) fn set_aside(path: &Path) -> std::io::Result<()> {
    crate::daemon::make_private(path);
    let mut bad = path.as_os_str().to_owned();
    bad.push(".bad");
    match std::fs::rename(path, PathBuf::from(bad)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        moved => moved,
    }
}

/// The name a device is shown with: one line of at most 40 characters, nothing hidden.
pub(super) fn device_name(name: &str) -> String {
    match crate::inbox::clean_name(name, 40) {
        name if name.is_empty() => "휴대폰".into(),
        name => name,
    }
}
