// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which firmware the drivers of the installed kernels may load on this
//! machine: for each device in it, each driver loaded, and each device that
//! may be plugged in later.
//!
//! A driver lists the files it loads in its module, by name or pattern, but
//! need not list them all: some put a name together as they run. So one that
//! asks the kernel for firmware may also load any file whose directory, or
//! the start of whose name, is a word in the module.

use object::read::elf::ElfFile64;
use object::{Endianness, Object, ObjectSection, ObjectSymbol};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// The buses a device may be plugged into at any time, as the names of the
/// devices on them start.
const PLUGGED_IN: [&str; 5] = ["usb:", "hid:", "sdio:", "pcmcia:", "ieee1394:"];

/// Every Wi-Fi driver needs it.
const WIFI: &str = "cfg80211";

/// Whether a driver may load one of `files`, as paths under
/// `/usr/lib/firmware`, on the machine whose root is `root`. An error leaves
/// it unknown.
pub(crate) fn may_load(root: &Path, files: &[String]) -> io::Result<bool> {
    let machine = Machine::read(root)?;
    let mut kernels = 0;
    for entry in fs::read_dir(root.join("usr/lib/modules"))? {
        let directory = entry?.path();
        if !directory.join("modules.dep").exists() {
            continue;
        }
        kernels += 1;
        if machine.may_load(&mut Kernel::read(directory)?, files)? {
            return Ok(true);
        }
    }
    if machine.devices.is_empty() || kernels == 0 {
        return Err(io::Error::other("no devices or no kernels are listed"));
    }
    Ok(false)
}

struct Machine {
    /// The name of each device, by which a kernel finds a driver for it.
    devices: BTreeSet<String>,
    /// The modules loaded.
    loaded: Vec<String>,
    has_thunderbolt: bool,
}

impl Machine {
    fn read(root: &Path) -> io::Result<Self> {
        let mut devices = BTreeSet::new();
        device_names(&root.join("sys/devices"), &mut devices)?;
        let loaded = fs::read_to_string(root.join("proc/modules"))?;
        let thunderbolt = fs::read_dir(root.join("sys/bus/thunderbolt/devices"));
        Ok(Self {
            devices,
            loaded: loaded
                .lines()
                .filter_map(|line| line.split(' ').next())
                .map(module_name)
                .collect(),
            has_thunderbolt: thunderbolt.is_ok_and(|mut devices| devices.next().is_some()),
        })
    }

    fn may_load(&self, kernel: &mut Kernel, files: &[String]) -> io::Result<bool> {
        let builtin = &kernel.builtin;
        if builtin.iter().any(|listed| matches_any(listed, files)) {
            return Ok(true);
        }
        let mut drivers: BTreeSet<String> = self.loaded.iter().cloned().collect();
        for (pattern, module) in &kernel.aliases {
            // A Wi-Fi card on the PCI bus is inside the computer; a graphics
            // or network card may come with a dock.
            let may_be_plugged_in = PLUGGED_IN.iter().any(|bus| pattern.starts_with(bus))
                || self.has_thunderbolt
                    && pattern.starts_with("pci:")
                    && !kernel.with_what_it_needs(module).contains(WIFI);
            if may_be_plugged_in || self.devices.iter().any(|device| matches(pattern, device)) {
                drivers.insert(module.clone());
            }
        }
        for driver in &drivers {
            if kernel.driver_loads(driver, files)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Adds the name of each device in `directory` and below.
fn device_names(directory: &Path, names: &mut BTreeSet<String>) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            // One unplugged meanwhile is gone.
            let _ = device_names(&entry.path(), names);
        } else if entry.file_name() == "modalias"
            && let Ok(name) = fs::read_to_string(entry.path())
        {
            names.insert(name.trim_end().to_owned());
        }
    }
    Ok(())
}

/// A module's name as the kernel gives it, which has no dash.
fn module_name(name: &str) -> String {
    name.replace('-', "_")
}

struct Kernel {
    directory: PathBuf,
    /// The file of each module, and the names of all it needs.
    modules: HashMap<String, (String, Vec<String>)>,
    /// The pattern of the devices each module drives, with the module.
    aliases: Vec<(String, String)>,
    /// The firmware that drivers in the kernel itself list.
    builtin: Vec<String>,
    /// The modules read so far.
    read: HashMap<String, Module>,
}

/// What a module says of the firmware it loads.
#[derive(Default)]
struct Module {
    /// Whether it asks the kernel for any.
    asks: bool,
    /// The files it lists, by name or pattern.
    lists: Vec<String>,
    /// The words in it, if it asks.
    words: BTreeSet<String>,
}

impl Kernel {
    fn read(directory: PathBuf) -> io::Result<Self> {
        let name = |path: &str| {
            let file = path.rsplit('/').next().unwrap_or(path);
            module_name(file.split(".ko").next().unwrap_or(file))
        };
        let modules = fs::read_to_string(directory.join("modules.dep"))?
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(path, needs)| {
                let needs = needs.split_whitespace().map(name).collect();
                (name(path), (path.to_owned(), needs))
            })
            .collect();
        let aliases = fs::read_to_string(directory.join("modules.alias"))?
            .lines()
            .filter_map(|line| line.strip_prefix("alias ")?.rsplit_once(' '))
            .map(|(pattern, module)| (pattern.to_owned(), module_name(module)))
            .collect();
        let builtin = fs::read(directory.join("modules.builtin.modinfo"))?;
        let builtin = entries(&builtin)
            .filter_map(|entry| Some(entry.split_once(".firmware=")?.1.to_owned()))
            .collect();
        Ok(Self {
            directory,
            modules,
            aliases,
            builtin,
            read: HashMap::new(),
        })
    }

    fn with_what_it_needs(&self, module: &str) -> BTreeSet<String> {
        let needs = self.modules.get(module).map(|(_, needs)| needs.iter());
        let needs = needs.into_iter().flatten().cloned();
        needs.chain([module.to_owned()]).collect()
    }

    /// Whether `driver`, or a module it needs, may load one of `files`.
    fn driver_loads(&mut self, driver: &str, files: &[String]) -> io::Result<bool> {
        for name in self.with_what_it_needs(driver) {
            // One loaded from a kernel that is no longer installed.
            let Some((path, _)) = self.modules.get(&name) else {
                continue;
            };
            if !self.read.contains_key(&name) {
                let module = Module::read(&self.directory.join(path))?;
                self.read.insert(name.clone(), module);
            }
            if files.iter().any(|file| self.read[&name].may_load(file)) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Module {
    fn read(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let mut data = Vec::new();
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("ko") => { &file }.read_to_end(&mut data)?,
            Some("zst") => zstd::Decoder::new(file)?.read_to_end(&mut data)?,
            Some("gz") => flate2::read::GzDecoder::new(file).read_to_end(&mut data)?,
            _ => return Err(io::Error::other("a module compressed in another way")),
        };
        let elf = ElfFile64::<Endianness>::parse(&*data).map_err(io::Error::other)?;
        let described = elf.section_by_name(".modinfo");
        let described = described.map_or(Ok(&[][..]), |section| section.data());
        let asks = elf.symbols().any(|symbol| {
            symbol.is_undefined() && symbol.name().is_ok_and(|name| name.contains("firmware"))
        });
        Ok(Self {
            asks,
            lists: entries(described.map_err(io::Error::other)?)
                .filter_map(|entry| Some(entry.strip_prefix("firmware=")?.to_owned()))
                .collect(),
            words: if asks { words(&data) } else { BTreeSet::new() },
        })
    }

    fn may_load(&self, file: &str) -> bool {
        let is_in_words = || match file.split_once('/') {
            Some((directory, _)) => self.words.contains(directory),
            None => self.words.iter().any(|word| is_start_of(word, file)),
        };
        self.lists.iter().any(|listed| matches(listed, file)) || self.asks && is_in_words()
    }
}

/// Whether `file` starts with `word`, and that says something of it.
fn is_start_of(word: &str, file: &str) -> bool {
    word.len() >= 3 && file.starts_with(word)
}

fn matches_any(listed: &str, files: &[String]) -> bool {
    files.iter().any(|file| matches(listed, file))
}

/// The entries of a module's description, each `name=value`.
fn entries(described: &[u8]) -> impl Iterator<Item = &str> {
    described
        .split(|&byte| byte == 0)
        .filter_map(|entry| str::from_utf8(entry).ok())
}

fn words(data: &[u8]) -> BTreeSet<String> {
    data.split(|byte| !byte.is_ascii_alphanumeric() && !b"_-".contains(byte))
        .filter(|word| word.len() >= 2)
        .map(|word| String::from_utf8_lossy(word).into_owned())
        .collect()
}

/// Whether `text` matches the whole of `pattern`, in which `*` is any text,
/// `?` any character, and `[0-9a]` one of those it has.
fn matches(pattern: &str, text: &str) -> bool {
    let (pattern, text) = (pattern.as_bytes(), text.as_bytes());
    let (mut at, mut read) = (0, 0);
    // Where to go on from when a later part does not match: the last `*`
    // takes one more.
    let mut last_star = None;
    while read < text.len() {
        if pattern.get(at) == Some(&b'*') {
            at += 1;
            last_star = Some((at, read));
        } else if let Some(length) = matches_one(&pattern[at..], text[read]) {
            at += length;
            read += 1;
        } else if let Some((after, taken)) = last_star {
            (at, read) = (after, taken + 1);
            last_star = Some((after, read));
        } else {
            return false;
        }
    }
    pattern[at..].iter().all(|&byte| byte == b'*')
}

/// The length of what `pattern` starts with, if that matches `byte`.
fn matches_one(pattern: &[u8], byte: u8) -> Option<usize> {
    let (&first, rest) = pattern.split_first()?;
    let end = rest.iter().position(|&byte| byte == b']');
    let (does, length) = match (first, end) {
        (b'?', _) => (true, 1),
        (b'[', Some(end)) => {
            let set = &rest[..end];
            let in_range = |range: &[u8]| range[1] == b'-' && (range[0]..=range[2]).contains(&byte);
            (set.contains(&byte) || set.windows(3).any(in_range), end + 2)
        }
        _ => (first == byte, 1),
    };
    does.then_some(length)
}

#[cfg(test)]
mod tests {
    use super::{Kernel, Machine, Module, matches};
    use std::path::PathBuf;

    const ATHEROS: &str = "pci:v000017CBd00001103sv000017AAsd00009309bc02sc80i00";
    const INTEL: &str = "pci:v00008086d00002723sv00008086sd00000084bc02sc80i00";

    /// A kernel with drivers of Wi-Fi and graphics cards on the PCI bus and
    /// of Bluetooth on USB, the last of which puts its files' names together.
    fn kernel() -> Kernel {
        let driver = |name: &str, needs: &[&str], lists: &[&str], words: &[&str]| {
            let needs = needs.iter().map(|&name| name.to_owned()).collect();
            let module = Module {
                asks: !words.is_empty(),
                lists: lists.iter().map(|&file| file.to_owned()).collect(),
                words: words.iter().map(|&word| word.to_owned()).collect(),
            };
            (name.to_owned(), needs, module)
        };
        let drivers = [
            driver("cfg80211", &[], &["regulatory.db"], &["regulatory"]),
            driver("mhi", &[], &[], &["mhi"]),
            driver(
                "ath11k_pci",
                &["mhi", "cfg80211"],
                &["ath11k/WCN6855/*"],
                &[],
            ),
            driver(
                "iwlwifi",
                &["cfg80211"],
                &["iwlwifi-cc-a0-77.ucode"],
                &["ucode"],
            ),
            driver("amdgpu", &[], &["amdgpu/navi10_*.bin"], &["amdgpu"]),
            driver("btusb", &[], &[], &["qca", "bin"]),
        ];
        let alias = |pattern: &str, module: &str| (pattern.to_owned(), module.to_owned());
        Kernel {
            directory: PathBuf::new(),
            aliases: vec![
                alias("pci:v000017CBd00001103sv*sd*bc*sc*i*", "ath11k_pci"),
                alias("pci:v00008086d00002723sv*sd*bc*sc*i*", "iwlwifi"),
                alias("pci:v00001002d*sv*sd*bc03sc*i*", "amdgpu"),
                alias("usb:v*p*d*dcE0dsc01dp01ic*isc*ip*in*", "btusb"),
            ],
            builtin: vec!["rtl_nic/rtl8125b-2.fw".to_owned()],
            modules: drivers
                .iter()
                .map(|(name, needs, _): &(String, Vec<String>, _)| {
                    (name.clone(), (String::new(), needs.clone()))
                })
                .collect(),
            read: drivers
                .into_iter()
                .map(|(name, _, module)| (name, module))
                .collect(),
        }
    }

    #[test]
    fn a_file_may_be_loaded_where_a_driver_for_it_has_or_may_get_a_device() {
        const WIFI: &str = "ath11k/WCN6855/hw2.1/amss.bin";
        const GRAPHICS: &str = "amdgpu/navi10_mec.bin";
        let may_load = |device: &str, loaded: &[&str], has_thunderbolt, file: &str| {
            let machine = Machine {
                devices: [device.to_owned()].into(),
                loaded: loaded.iter().map(|&name| name.to_owned()).collect(),
                has_thunderbolt,
            };
            machine.may_load(&mut kernel(), &[file.to_owned()]).unwrap()
        };

        assert!(may_load(ATHEROS, &[], false, WIFI));
        assert!(!may_load(INTEL, &[], false, WIFI));
        // Its device may be off for now.
        assert!(may_load(INTEL, &["ath11k_pci"], false, WIFI));
        assert!(!may_load(INTEL, &[], true, WIFI));
        assert!(!may_load(INTEL, &[], false, GRAPHICS));
        assert!(may_load(INTEL, &[], true, GRAPHICS));
        // On USB, whether or not one is plugged in.
        assert!(may_load(INTEL, &[], false, "qca/rampatch_usb_00130200.bin"));
        assert!(may_load(INTEL, &[], false, "rtl_nic/rtl8125b-2.fw"));
    }

    #[test]
    fn a_pattern_matches_as_the_kernel_writes_them() {
        for (pattern, text) in [
            ("usb:v0421p*d059[2-9]dc*", "usb:v0421p0019d0594dc00"),
            ("a[bc]?*", "acd"),
            ("*ab", "aab"),
        ] {
            assert!(matches(pattern, text), "{pattern} {text}");
        }
        for (pattern, text) in [("d059[2-9]", "d0591"), ("ab", "abc"), ("a*c", "ab")] {
            assert!(!matches(pattern, text), "{pattern} {text}");
        }
    }
}
