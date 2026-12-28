use rusb::{DeviceHandle, GlobalContext, TransferType};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static USB_IO_LOCK: Mutex<()> = Mutex::new(());

fn usb_io_guard() -> std::sync::MutexGuard<'static, ()> {
    USB_IO_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

const VENDOR_ID: u16 = 0x04b8;
const PRODUCT_ID: u16 = 0x016b;
const HEADER_BYTES: usize = 64;
const MAX_PAYLOAD: usize = 64 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsbScanner {
    pub bus: u8,
    pub address: u8,
    pub port: String,
    pub(crate) interface: u8,
    pub(crate) endpoint_out: u8,
    pub(crate) endpoint_in: u8,
}

fn select_maintenance_interface(candidates: &[(u8, u8, u8)]) -> Option<(u8, u8, u8)> {
    candidates.iter().copied()
        .find(|candidate| *candidate == (0, 0x01, 0x82))
        .or_else(|| candidates.first().copied())
}

pub fn discover() -> Result<Vec<UsbScanner>, String> {
    let devices = rusb::devices().map_err(|e| format!("Cannot list USB devices: {e}"))?;
    let mut found = Vec::new();
    for device in devices.iter() {
        let descriptor = match device.device_descriptor() {
            Ok(d) if d.vendor_id() == VENDOR_ID && d.product_id() == PRODUCT_ID => d,
            _ => continue,
        };
        let config = match device.active_config_descriptor().or_else(|_| device.config_descriptor(0)) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let mut candidates = Vec::new();
        for interface in config.interfaces() {
            for descriptor in interface.descriptors() {
                let mut out = None;
                let mut input = None;
                for endpoint in descriptor.endpoint_descriptors() {
                    if endpoint.transfer_type() != TransferType::Bulk {
                        continue;
                    }
                    match endpoint.direction() {
                        rusb::Direction::Out => out = Some(endpoint.address()),
                        rusb::Direction::In => input = Some(endpoint.address()),
                    }
                }
                if let (Some(endpoint_out), Some(endpoint_in)) = (out, input) {
                    candidates.push((descriptor.interface_number(), endpoint_out, endpoint_in));
                }
            }
        }
        if let Some((interface, endpoint_out, endpoint_in)) = select_maintenance_interface(&candidates) {
            let port = device.port_numbers().map(|p| {
                p.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(".")
            }).unwrap_or_default();
            found.push(UsbScanner {
                bus: device.bus_number(),
                address: device.address(),
                port,
                interface,
                endpoint_out,
                endpoint_in,
            });
        }
        let _ = descriptor;
    }
    Ok(found)
}

fn one_scanner() -> Result<UsbScanner, String> {
    let scanners = discover()?;
    match scanners.len() {
        0 => Err("No FF-680W found. Connect it by USB and switch it on.".into()),
        1 => Ok(scanners.into_iter().next().unwrap()),
        _ => Err("More than one FF-680W is connected. Connect only the intended scanner.".into()),
    }
}

pub fn usb_device_name(scanner: &UsbScanner) -> String {
    format!("epsonds:libusb:{:03}:{:03}", scanner.bus, scanner.address)
}

pub fn first_usb_device_name() -> Result<Option<String>, String> {
    Ok(discover()?.first().map(usb_device_name))
}

pub fn parse_usb_bus_address(device_name: &str) -> Option<(u8, u8)> {
    let rest = device_name.strip_prefix("epsonds:libusb:")?;
    let mut parts = rest.split(':');
    let (Some(bus), Some(address), None) = (parts.next(), parts.next(), parts.next()) else { return None };
    Some((bus.parse().ok()?, address.parse().ok()?))
}

trait Transport {
    fn write(&mut self, data: &[u8], timeout: Duration) -> Result<usize, String>;
    fn read(&mut self, size: usize, timeout: Duration) -> Result<Vec<u8>, String>;
}

struct UsbTransport {
    handle: DeviceHandle<GlobalContext>,
    scanner: UsbScanner,
    last_in: Option<Instant>,
}

impl UsbTransport {
    fn open(scanner: &UsbScanner) -> Result<Self, String> {
        let devices = rusb::devices().map_err(|e| e.to_string())?;
        let device = devices.iter().find(|d| {
            d.bus_number() == scanner.bus && d.address() == scanner.address
                && d.device_descriptor().map(|d| d.vendor_id() == VENDOR_ID && d.product_id() == PRODUCT_ID).unwrap_or(false)
        }).ok_or("The FF-680W is no longer present on USB")?;
        let handle = device.open().map_err(|e| format!("Cannot open the scanner: {e}"))?;
        let _ = handle.set_auto_detach_kernel_driver(true);
        handle.claim_interface(scanner.interface).map_err(|e| {
            if e == rusb::Error::Busy {
                "Scanner is busy. Quit Epson FastFoto / Epson Scan 2 and try again.".into()
            } else {
                format!("Cannot claim the scanner: {e}")
            }
        })?;
        Ok(Self { handle, scanner: scanner.clone(), last_in: None })
    }
}

impl Transport for UsbTransport {
    fn write(&mut self, data: &[u8], timeout: Duration) -> Result<usize, String> {
        if let Some(last) = self.last_in {
            let gap = Duration::from_millis(3);
            if last.elapsed() < gap {
                std::thread::sleep(gap - last.elapsed());
            }
        }
        match self.handle.write_bulk(self.scanner.endpoint_out, data, timeout) {
            Ok(n) => Ok(n),
            Err(rusb::Error::Timeout) => Ok(0),
            Err(e) => Err(format!("USB write failed: {e}")),
        }
    }

    fn read(&mut self, size: usize, timeout: Duration) -> Result<Vec<u8>, String> {
        let mut data = vec![0u8; size];
        let result = self.handle.read_bulk(self.scanner.endpoint_in, &mut data, timeout);
        self.last_in = Some(Instant::now());
        match result {
            Ok(n) => {
                data.truncate(n);
                Ok(data)
            }
            Err(rusb::Error::Timeout) => Ok(Vec::new()),
            Err(e) => Err(format!("USB read failed: {e}")),
        }
    }
}

impl Drop for UsbTransport {
    fn drop(&mut self) {
        let _ = self.handle.release_interface(self.scanner.interface);
    }
}

#[derive(Debug)]
struct ProtocolError {
    message: String,
    reconnect: bool,
    uncertain: bool,
}

struct Maintenance<'a, T: Transport> {
    transport: &'a mut T,
    deadline: Instant,
    owned: bool,
    synchronized: bool,
    attempted_io: bool,
    parameter_attempted: bool,
    cleaning_up: bool,
}

struct Reply {
    payload: Vec<u8>,
    parameter_status: Option<[u8; 4]>,
}

impl<'a, T: Transport> Maintenance<'a, T> {
    fn new(transport: &'a mut T) -> Self {
        Self {
            transport,
            deadline: Instant::now() + Duration::from_secs(15),
            owned: false,
            synchronized: true,
            attempted_io: false,
            parameter_attempted: false,
            cleaning_up: false,
        }
    }

    fn error(&self, message: impl Into<String>) -> ProtocolError {
        ProtocolError {
            message: message.into(),
            reconnect: !self.synchronized,
            uncertain: self.parameter_attempted,
        }
    }

    fn timeout(&mut self) -> Result<Duration, ProtocolError> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(self.error("The scanner settings operation timed out."));
        }
        Ok((self.deadline - now).min(Duration::from_millis(250)))
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), ProtocolError> {
        let mut rest = data;
        while !rest.is_empty() {
            let timeout = self.timeout()?;
            self.attempted_io = true;
            let taken = self.transport.write(rest, timeout).map_err(|e| self.error(e))?;
            if taken > rest.len() {
                return Err(self.error("Invalid USB transfer length"));
            }
            rest = &rest[taken..];
            if taken == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }

    fn read_exact(&mut self, length: usize) -> Result<Vec<u8>, ProtocolError> {
        let mut answer = Vec::with_capacity(length);
        while answer.len() < length {
            let timeout = self.timeout()?;
            let data = self.transport.read(length - answer.len(), timeout).map_err(|e| self.error(e))?;
            if data.len() > length - answer.len() {
                return Err(self.error("The scanner returned too much USB data"));
            }
            answer.extend(data);
        }
        Ok(answer)
    }

    fn acquire(&mut self) -> Result<(), ProtocolError> {
        self.synchronized = false;
        self.write_all(b"\x1cZ")?;
        if self.read_exact(1)? != b"\x06" {
            return Err(self.error("The scanner did not grant access to its settings. It may be busy."));
        }
        self.owned = true;
        self.synchronized = true;
        Ok(())
    }

    fn command(&mut self, name: &[u8; 4], payload: &[u8]) -> Result<Reply, ProtocolError> {
        if !self.cleaning_up && Instant::now() >= self.deadline {
            return Err(self.error("The scanner settings operation timed out."));
        }
        self.synchronized = false;
        self.parameter_attempted |= name == b"PARA";
        let mut header = name.to_vec();
        header.extend_from_slice(format!("x{:07X}", payload.len()).as_bytes());
        self.write_all(&header)?;
        if !payload.is_empty() {
            self.write_all(payload)?;
        }
        let reply_header = self.read_exact(HEADER_BYTES)?;
        if &reply_header[..4] != name || reply_header[4] != b'x'
            || !reply_header[5..12].iter().all(|b| b.is_ascii_hexdigit())
        {
            return Err(self.error("Unexpected scanner settings reply header"));
        }
        let length = usize::from_str_radix(std::str::from_utf8(&reply_header[5..12]).unwrap(), 16)
            .map_err(|_| self.error("Invalid scanner settings reply length"))?;
        if length > MAX_PAYLOAD {
            return Err(self.error("Scanner settings reply exceeds the supported size"));
        }
        let body = self.read_exact(length)?;
        let (error, not_ready, parameter_status) = statuses(&reply_header[12..]).map_err(|e| self.error(e))?;
        self.synchronized = true;
        if error {
            return Err(self.error("The scanner reported a settings error"));
        }
        if not_ready.is_some_and(|s| s != *b"NONE") {
            return Err(self.error("The scanner is busy or its settings are reserved"));
        }
        Ok(Reply { payload: body, parameter_status })
    }

    fn finish(&mut self) -> Result<(), ProtocolError> {
        if !self.owned || !self.synchronized {
            return Ok(());
        }
        self.cleaning_up = true;
        self.deadline = Instant::now() + Duration::from_secs(2);
        if let Err(mut e) = self.command(b"FIN ", &[]) {
            self.synchronized = false;
            e.reconnect = true;
            return Err(e);
        }
        self.owned = false;
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct TimerCapability {
    pub values: Vec<u16>,
    pub minimum: Option<u16>,
    pub maximum: Option<u16>,
}

impl TimerCapability {
    fn accepts(&self, value: u16) -> bool {
        if !self.values.is_empty() {
            self.values.contains(&value)
        } else {
            self.minimum.is_some_and(|min| value >= min)
                && self.maximum.is_some_and(|max| value <= max)
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PowerSnapshot {
    pub scanner: UsbScanner,
    pub sleep_minutes: Option<u16>,
    pub power_off_minutes: Option<u16>,
    pub sleep_capability: Option<TimerCapability>,
    pub power_off_capability: Option<TimerCapability>,
}

#[derive(Deserialize)]
pub struct PowerChanges {
    pub sleep_minutes: Option<u16>,
    pub power_off_minutes: Option<u16>,
}

#[derive(Clone, Debug)]
enum Token {
    Word([u8; 4]),
    Number(i32),
    Binary,
}

fn tokens(data: &[u8], require_terminator: bool) -> Result<Vec<Token>, String> {
    let mut result = Vec::new();
    let mut offset = 0usize;
    let mut terminated = false;
    while offset < data.len() {
        if offset + 4 > data.len() {
            return Err("Incomplete scanner settings data".into());
        }
        let word: [u8; 4] = data[offset..offset + 4].try_into().unwrap();
        offset += 4;
        if &word == b"#---" {
            let valid_padding = data[offset..].chunks(4).all(|chunk| {
                chunk == b"#---" || chunk.iter().all(|b| *b == b' ' || *b == 0)
            });
            if !valid_padding {
                return Err("Data after scanner settings terminator".into());
            }
            terminated = true;
            break;
        }
        let mut number_word = word.to_vec();
        if matches!(word[0], b'i' | b'x') {
            if offset + 4 > data.len() {
                return Err("Incomplete scanner settings number".into());
            }
            number_word.extend_from_slice(&data[offset..offset + 4]);
            offset += 4;
        }
        match word[0] {
            b'd' | b'i' | b'x' => {
                let radix = if word[0] == b'x' { 16 } else { 10 };
                let text = std::str::from_utf8(&number_word[1..]).map_err(|_| "Invalid numeric setting")?;
                let valid = if word[0] == b'd' {
                    text.len() == 3 && text.bytes().all(|b| b.is_ascii_digit())
                } else if word[0] == b'x' {
                    text.len() == 7 && text.bytes().all(|b| b.is_ascii_hexdigit())
                } else {
                    !text.is_empty() && text.trim_start_matches('-').bytes().all(|b| b.is_ascii_digit())
                };
                if !valid {
                    return Err("Invalid numeric scanner setting".into());
                }
                result.push(Token::Number(i32::from_str_radix(text.trim_start_matches('+'), radix).map_err(|_| "Invalid numeric setting")?));
            }
            b'h' => {
                if !word[1..].iter().all(|b| b.is_ascii_hexdigit()) {
                    return Err("Invalid scanner binary length".into());
                }
                let length = usize::from_str_radix(std::str::from_utf8(&word[1..]).unwrap(), 16).map_err(|_| "Invalid binary length")?;
                offset = offset.checked_add(length.div_ceil(4) * 4).ok_or("Invalid binary length")?;
                if offset > data.len() {
                    return Err("Incomplete scanner binary data".into());
                }
                result.push(Token::Binary);
            }
            _ => result.push(Token::Word(word)),
        }
    }
    if require_terminator && !terminated {
        return Err("Unterminated scanner settings reply".into());
    }
    Ok(result)
}

fn statuses(data: &[u8]) -> Result<(bool, Option<[u8; 4]>, Option<[u8; 4]>), String> {
    let fields = tokens(data, true)?;
    let (mut error, mut ready, mut parameter) = (false, None, None);
    let mut i = 0;
    while i < fields.len() {
        let Token::Word(key) = fields[i] else { i += 1; continue };
        i += 1;
        let count = match &key {
            b"#err" => 2,
            b"#nrd" | b"#par" => 1,
            _ => continue,
        };
        if i + count > fields.len() {
            return Err("Incomplete scanner reply status".into());
        }
        let mut values = Vec::new();
        for field in &fields[i..i + count] {
            let Token::Word(value) = field else { return Err("Invalid scanner reply status".into()) };
            if value.starts_with(b"#") {
                return Err("Invalid scanner reply status".into());
            }
            values.push(*value);
        }
        i += count;
        match &key {
            b"#err" => {
                if error { return Err("Duplicate scanner error status".into()) }
                error = true;
            }
            b"#nrd" => {
                if ready.is_some() || (values[0] != *b"NONE" && ![b"BUSY", b"WUP ", b"RSVD", b"AFEN"].contains(&&values[0])) {
                    return Err("Unknown scanner readiness status".into());
                }
                ready = Some(values[0]);
            }
            b"#par" => {
                if parameter.is_some() || ![b"OK  ", b"FAIL", b"LOST"].contains(&&values[0]) {
                    return Err("Unknown scanner parameter status".into());
                }
                parameter = Some(values[0]);
            }
            _ => {}
        }
    }
    Ok((error, ready, parameter))
}

fn power_fields(data: &[u8]) -> Result<[Option<Vec<Token>>; 2], String> {
    let mut fields: [Option<Vec<Token>>; 2] = [None, None];
    let mut current: Option<usize> = None;
    for token in tokens(data, false)? {
        if let Token::Word(word) = token {
            if word.starts_with(b"#") {
                let next = match &word {
                    b"#SAV" => Some(0),
                    b"#POF" => Some(1),
                    _ => None,
                };
                if let Some(index) = next {
                    if fields[index].is_some() {
                        return Err("Duplicate scanner power setting".into());
                    }
                    fields[index] = Some(Vec::new());
                }
                current = next;
                continue;
            }
        }
        if let Some(index) = current {
            fields[index].as_mut().unwrap().push(token);
        }
    }
    Ok(fields)
}

fn capability(values: &Option<Vec<Token>>) -> Result<Option<TimerCapability>, String> {
    let Some(values) = values else { return Ok(None) };
    if values.is_empty() {
        return Err("Invalid empty timer capability".into());
    }
    let numbers: Result<Vec<u16>, String> = values[1..].iter().map(|t| match t {
        Token::Number(n) if (0..=999).contains(n) => Ok(*n as u16),
        _ => Err("Invalid timer capability value".into()),
    }).collect();
    let numbers = numbers?;
    match &values[0] {
        Token::Word(word) if word == b"RANG" && numbers.len() == 2 && numbers[0] <= numbers[1] => Ok(Some(TimerCapability {
            values: Vec::new(), minimum: Some(numbers[0]), maximum: Some(numbers[1]),
        })),
        Token::Word(word) if word == b"LIST" && !numbers.is_empty() => Ok(Some(TimerCapability {
            values: numbers, minimum: None, maximum: None,
        })),
        _ => Err("Invalid timer range or list".into()),
    }
}

fn parse_capabilities(data: &[u8]) -> Result<[Option<TimerCapability>; 2], String> {
    let fields = power_fields(data)?;
    Ok([capability(&fields[0])?, capability(&fields[1])?])
}

fn parse_current(data: &[u8], capabilities: &[Option<TimerCapability>; 2]) -> Result<[Option<u16>; 2], String> {
    let fields = power_fields(data)?;
    let mut answer = [None, None];
    for i in 0..2 {
        let (Some(capability), Some(values)) = (&capabilities[i], &fields[i]) else { continue };
        if values.len() != 1 {
            return Err("Invalid current timer value".into());
        }
        let Token::Number(value) = values[0] else { return Err("Invalid current timer value".into()) };
        if !(0..=999).contains(&value) || !capability.accepts(value as u16) {
            return Err("Current timer is outside its capabilities".into());
        }
        answer[i] = Some(value as u16);
    }
    Ok(answer)
}

fn snapshot<T: Transport>(session: &mut Maintenance<T>, scanner: &UsbScanner) -> Result<PowerSnapshot, ProtocolError> {
    let capabilities = parse_capabilities(&session.command(b"CAPA", &[])?.payload).map_err(|e| session.error(e))?;
    let current = parse_current(&session.command(b"RESA", &[])?.payload, &capabilities).map_err(|e| session.error(e))?;
    Ok(PowerSnapshot {
        scanner: scanner.clone(),
        sleep_minutes: current[0],
        power_off_minutes: current[1],
        sleep_capability: capabilities[0].clone(),
        power_off_capability: capabilities[1].clone(),
    })
}

fn apply<T: Transport>(session: &mut Maintenance<T>, before: &PowerSnapshot, changes: &PowerChanges) -> Result<PowerSnapshot, ProtocolError> {
    let fields = [
        (b"#SAV", changes.sleep_minutes, before.sleep_minutes, &before.sleep_capability),
        (b"#POF", changes.power_off_minutes, before.power_off_minutes, &before.power_off_capability),
    ];
    let mut payload = Vec::new();
    for (key, wanted, current, capability) in fields {
        let Some(wanted) = wanted else { continue };
        if current.is_none() || capability.as_ref().is_none_or(|c| !c.accepts(wanted)) {
            return Err(session.error("The requested timer is unavailable or outside its current limits"));
        }
        if Some(wanted) != current {
            payload.extend_from_slice(key);
            payload.extend_from_slice(format!("d{wanted:03}").as_bytes());
        }
    }
    if payload.is_empty() {
        return Ok(before.clone());
    }
    let reply = session.command(b"PARA", &payload)?;
    if reply.parameter_status != Some(*b"OK  ") {
        return Err(ProtocolError {
            message: "The scanner did not confirm the changes. Settings may have changed; refresh them.".into(),
            reconnect: false,
            uncertain: true,
        });
    }
    let capabilities = [before.sleep_capability.clone(), before.power_off_capability.clone()];
    let current = parse_current(&session.command(b"RESA", &[])?.payload, &capabilities).map_err(|e| session.error(e))?;
    let after = PowerSnapshot {
        scanner: before.scanner.clone(),
        sleep_minutes: current[0],
        power_off_minutes: current[1],
        sleep_capability: capabilities[0].clone(),
        power_off_capability: capabilities[1].clone(),
    };
    if changes.sleep_minutes.is_some_and(|v| Some(v) != after.sleep_minutes)
        || changes.power_off_minutes.is_some_and(|v| Some(v) != after.power_off_minutes)
    {
        return Err(session.error("The scanner returned different settings after Apply"));
    }
    Ok(after)
}

#[derive(Serialize, Deserialize)]
struct RecoveryNote {
    bus: u8,
    address: u8,
    port: String,
}

fn recovery_path(root: &Path) -> PathBuf {
    root.join("scanner-recovery.json")
}

fn unclean_path(root: &Path) -> PathBuf {
    root.join("scanner-unclean.json")
}

fn require_ready(root: &Path) -> Result<(), String> {
    if recovery_path(root).exists() {
        return Err("A previous scanner settings session did not finish safely. Turn the scanner off and on, then use Confirm power cycle & reconnect before scanning or changing settings.".into());
    }
    Ok(())
}

fn begin_recovery(root: &Path, scanner: &UsbScanner) -> Result<(), String> {
    require_ready(root)?;
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let note = RecoveryNote { bus: scanner.bus, address: scanner.address, port: scanner.port.clone() };
    let temporary = root.join(".scanner-recovery.tmp");
    fs::write(&temporary, serde_json::to_vec(&note).unwrap()).map_err(|e| format!("Recovery state could not be saved. No scanner commands were sent: {e}"))?;
    fs::rename(temporary, recovery_path(root)).map_err(|e| e.to_string())
}

fn validate_reconnection(note: &RecoveryNote, visible: &[UsbScanner]) -> Result<(), String> {
    let replacements: Vec<_> = visible.iter().filter(|s| s.port == note.port).collect();
    if replacements.len() != 1 {
        return Err("After powering the scanner off and on, wait until exactly one FF-680W is visible at its original USB port, then confirm again.".into());
    }
    Ok(())
}

pub fn check_reconnection(root: &Path) -> Result<String, String> {
    let text = fs::read_to_string(recovery_path(root)).map_err(|_| "No scanner recovery check is pending.".to_string())?;
    let note: RecoveryNote = serde_json::from_str(&text).map_err(|_| "Saved scanner recovery state is unreadable. Repair it while the scanner is off.".to_string())?;
    let visible = discover()?;
    validate_reconnection(&note, &visible)?;
    fs::remove_file(recovery_path(root)).map_err(|e| e.to_string())?;
    Ok("Power cycle confirmed and the FF-680W is visible at its original USB port. Scanner operations are available again.".into())
}

pub fn read_power(root: &Path) -> Result<PowerSnapshot, String> {
    run_power(root, None)
}

pub fn apply_power(root: &Path, changes: PowerChanges) -> Result<PowerSnapshot, String> {
    run_power(root, Some(changes))
}

fn run_power(root: &Path, changes: Option<PowerChanges>) -> Result<PowerSnapshot, String> {
    let _guard = usb_io_guard();
    require_ready(root)?;
    let scanner = one_scanner()?;
    let mut transport = UsbTransport::open(&scanner)?;
    begin_recovery(root, &scanner)?;
    let mut session = Maintenance::new(&mut transport);
    let mut result = (|| {
        session.acquire()?;
        let before = snapshot(&mut session, &scanner)?;
        match &changes {
            Some(changes) => apply(&mut session, &before, changes),
            None => Ok(before),
        }
    })();
    let cleanup = session.finish();
    if cleanup.is_ok() && (!session.attempted_io || (!session.owned && session.synchronized)) {
        let _ = fs::remove_file(recovery_path(root));
    }
    if let Err(e) = cleanup {
        result = Err(e);
    }
    result.map_err(|e| {
        let mut message = e.message;
        if e.uncertain {
            message.push_str(" The change was not verified; it was not retried.");
        }
        if e.reconnect || recovery_path(root).exists() {
            message.push_str(" Turn the scanner off and on, then use Confirm power cycle & reconnect before continuing.");
        }
        message
    })
}

#[derive(Serialize, Deserialize)]
struct UncleanNote {
    bus: u8,
    address: u8,
    written: i64,
}

pub fn mark_scan_unclean(root: &Path, bus: u8, address: u8) {
    let note = UncleanNote { bus, address, written: chrono::Utc::now().timestamp() };
    if fs::create_dir_all(root).is_ok() {
        let _ = fs::write(unclean_path(root), serde_json::to_vec(&note).unwrap());
    }
}

fn own_unclean_session(root: &Path, scanner: &UsbScanner) -> bool {
    fs::read_to_string(unclean_path(root)).ok()
        .and_then(|s| serde_json::from_str::<UncleanNote>(&s).ok())
        .is_some_and(|n| n.bus == scanner.bus && n.address == scanner.address
            && (0..=86400).contains(&(chrono::Utc::now().timestamp() - n.written)))
}

struct CheckConversation<'a, T: Transport> {
    transport: &'a mut T,
}

impl<'a, T: Transport> CheckConversation<'a, T> {
    fn send(&mut self, data: &[u8]) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut rest = data;
        while !rest.is_empty() {
            if Instant::now() >= deadline {
                return Err("Scanner did not accept a complete USB command".into());
            }
            let taken = self.transport.write(rest, Duration::from_millis(250))?;
            if taken > rest.len() {
                return Err("Invalid USB transfer length".into());
            }
            rest = &rest[taken..];
        }
        Ok(())
    }

    fn reply(&mut self, wait: Duration) -> Result<Option<Vec<u8>>, String> {
        let deadline = Instant::now() + wait;
        loop {
            let data = self.transport.read(512, Duration::from_millis(250))?;
            if !data.is_empty() {
                return Ok(Some(data));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }

    fn drain(&mut self) -> Result<(), String> {
        for _ in 0..32 {
            if self.transport.read(512, Duration::from_millis(50))?.is_empty() {
                break;
            }
        }
        Ok(())
    }

    fn finish(&mut self, wait: Duration) {
        if self.send(b"FIN x0000000").is_ok() {
            let _ = self.reply(wait);
            let _ = self.drain();
        }
    }
}

fn ensure_ready<T: Transport>(transport: &mut T, allow_filler: bool) -> Result<String, String> {
    ensure_ready_with_timeouts(transport, allow_filler, Duration::from_secs(15), Duration::from_secs(2))
}

fn ensure_ready_with_timeouts<T: Transport>(
    transport: &mut T,
    allow_filler: bool,
    hello_wait: Duration,
    fin_wait: Duration,
) -> Result<String, String> {
    let mut talk = CheckConversation { transport };
    talk.drain()?;
    talk.send(b"\x1cX")?;
    let reply = talk.reply(hello_wait)?;
    if reply.as_ref().is_some_and(|r| r.starts_with(b"\x06")) {
        talk.finish(fin_wait);
        return Ok("Scanner communication check passed".into());
    }
    if reply.is_none() && !allow_filler {
        return Err("The scanner did not answer. It may be busy or waking; no recovery filler was sent.".into());
    }
    let mut freed = false;
    if reply.is_none() {
        for _ in 0..128 {
            talk.send(&[b' '; 64])?;
            if !talk.transport.read(512, Duration::from_millis(300))?.is_empty() {
                freed = true;
                break;
            }
        }
        if !freed {
            return Err("The scanner did not recover after the bounded recovery attempt".into());
        }
    }
    talk.drain()?;
    talk.finish(fin_wait);
    talk.send(b"\x1cX")?;
    if !talk.reply(hello_wait)?.is_some_and(|r| r.starts_with(b"\x06")) {
        return Err("The scanner did not pass verification after recovery".into());
    }
    talk.finish(fin_wait);
    Ok(if freed { "Scanner communication recovered".into() } else { "Scanner session closed cleanly".into() })
}

fn wake_up_with_timeouts<T: Transport>(
    transport: &mut T,
    hello_wait: Duration,
    fin_wait: Duration,
) -> Result<(), String> {
    let mut talk = CheckConversation { transport };
    talk.drain()?;
    talk.send(b"\x1cX")?;
    let reply = talk.reply(hello_wait)?;
    match reply {
        Some(r) if r.starts_with(b"\x06") => {
            talk.finish(fin_wait);
            Ok(())
        }
        Some(_) => {
            talk.drain()?;
            talk.finish(fin_wait);
            Err("The scanner gave an unexpected reply to the wake-up check. Try Check again, or quit other scanning apps.".into())
        }
        None => Err("The scanner did not answer the wake-up check yet (it may still be waking up or busy). It will be checked again automatically.".into()),
    }
}

pub fn wake(root: &Path, device_name: &str) -> Result<(), String> {
    let Some((bus, address)) = parse_usb_bus_address(device_name) else { return Ok(()) };
    let _guard = usb_io_guard();
    require_ready(root)?;
    let scanner = discover()?.into_iter().find(|s| s.bus == bus && s.address == address)
        .ok_or("The USB scanner disappeared. Check its connection and try again.")?;
    if own_unclean_session(root, &scanner) {
        return Err("The last scan ended uncleanly. Press Scan to run the scanner's recovery check.".into());
    }
    let mut transport = UsbTransport::open(&scanner)?;
    wake_up_with_timeouts(&mut transport, Duration::from_secs(15), Duration::from_secs(2))
}

pub fn preflight(root: &Path, device_name: &str) -> Result<Option<String>, String> {
    let Some((bus, address)) = parse_usb_bus_address(device_name) else { return Ok(None) };
    let _guard = usb_io_guard();
    require_ready(root)?;
    let scanner = discover()?.into_iter().find(|s| s.bus == bus && s.address == address)
        .ok_or("The USB scanner disappeared. Check its connection and try again.")?;
    let allow_filler = own_unclean_session(root, &scanner);
    let mut transport = UsbTransport::open(&scanner)?;
    let result = ensure_ready(&mut transport, allow_filler)?;
    let _ = fs::remove_file(unclean_path(root));
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[derive(Default)]
    struct Fake {
        writes: Vec<Vec<u8>>,
        reads: VecDeque<Vec<u8>>,
    }

    impl Transport for Fake {
        fn write(&mut self, data: &[u8], _timeout: Duration) -> Result<usize, String> {
            self.writes.push(data.to_vec());
            Ok(data.len())
        }
        fn read(&mut self, size: usize, _timeout: Duration) -> Result<Vec<u8>, String> {
            if self.reads.is_empty() {
                return Ok(Vec::new());
            }
            let mut data = self.reads.pop_front().unwrap();
            assert!(data.len() <= size);
            Ok(data.split_off(0))
        }
    }

    fn header(name: &[u8; 4], payload: &[u8], status: &[u8]) -> Vec<u8> {
        let mut h = format!("{}x{:07X}", String::from_utf8_lossy(name), payload.len()).into_bytes();
        h.extend_from_slice(status);
        h.resize(64, b' ');
        h
    }

    fn script_power(fake: &mut Fake, include_write: bool) {
        fake.reads.push_back(vec![6]);
        fake.reads.push_back(header(b"CAPA", b"#SAVRANGd001d120#POFLISTd000d030d060", b"#---"));
        fake.reads.push_back(b"#SAVRANGd001d120#POFLISTd000d030d060".to_vec());
        fake.reads.push_back(header(b"RESA", b"#SAVd015#POFd030", b"#---"));
        fake.reads.push_back(b"#SAVd015#POFd030".to_vec());
        if include_write {
            fake.reads.push_back(header(b"PARA", b"", b"#parOK  #---"));
            fake.reads.push_back(header(b"RESA", b"#SAVd030#POFd030", b"#---"));
            fake.reads.push_back(b"#SAVd030#POFd030".to_vec());
        }
        fake.reads.push_back(header(b"FIN ", b"", b"#---"));
    }

    #[test]
    fn maintenance_interface_prefers_ff_680w_channel() {
        let candidates = [(1, 0x08, 0x89), (0, 0x01, 0x82)];
        assert_eq!(select_maintenance_interface(&candidates), Some((0, 0x01, 0x82)));
        assert_eq!(select_maintenance_interface(&candidates[..1]), Some((1, 0x08, 0x89)));
        assert_eq!(select_maintenance_interface(&[]), None);
    }

    #[test]
    #[ignore]
    fn hardware_power_read() {
        let root = std::env::temp_dir().join(format!("ffl-usb-acceptance-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let scanners = discover().unwrap();
        println!("USB scanners: {scanners:?}");
        for device in rusb::devices().unwrap().iter() {
            let Ok(descriptor) = device.device_descriptor() else { continue };
            if descriptor.vendor_id() != VENDOR_ID || descriptor.product_id() != PRODUCT_ID { continue; }
            let config = device.active_config_descriptor().unwrap();
            for interface in config.interfaces() {
                for descriptor in interface.descriptors() {
                    println!("interface {} class {}/{}/{}", descriptor.interface_number(), descriptor.class_code(), descriptor.sub_class_code(), descriptor.protocol_code());
                    for endpoint in descriptor.endpoint_descriptors() {
                        println!("  endpoint {:#04x} {:?} {:?}", endpoint.address(), endpoint.direction(), endpoint.transfer_type());
                    }
                }
            }
        }
        let answer = read_power(&root).unwrap();
        println!("Power snapshot: {answer:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore]
    fn hardware_scan_preflight() {
        let root = std::env::temp_dir().join(format!("ffl-usb-preflight-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let scanner = one_scanner().unwrap();
        let device = format!("epsonds:libusb:{:03}:{:03}", scanner.bus, scanner.address);
        let answer = preflight(&root, &device).unwrap().unwrap();
        println!("{answer}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn power_apply_sends_only_changes_and_verifies() {
        let mut fake = Fake::default();
        script_power(&mut fake, true);
        let scanner = UsbScanner { bus: 1, address: 2, port: "1.2".into(), interface: 0, endpoint_out: 1, endpoint_in: 0x82 };
        let mut session = Maintenance::new(&mut fake);
        session.acquire().unwrap();
        let before = snapshot(&mut session, &scanner).unwrap();
        let after = apply(&mut session, &before, &PowerChanges { sleep_minutes: Some(30), power_off_minutes: Some(30) }).unwrap();
        assert_eq!(after.sleep_minutes, Some(30));
        assert!(session.parameter_attempted);
        session.finish().unwrap();
        assert!(fake.writes.iter().any(|w| w == b"#SAVd030"));
        assert!(!fake.writes.iter().any(|w| w == b"#POFd030"));
    }

    #[test]
    fn rejected_write_is_not_retried() {
        let mut fake = Fake::default();
        fake.reads.push_back(vec![6]);
        fake.reads.push_back(header(b"CAPA", b"#SAVRANGd001d120", b"#---"));
        fake.reads.push_back(b"#SAVRANGd001d120".to_vec());
        fake.reads.push_back(header(b"RESA", b"#SAVd015", b"#---"));
        fake.reads.push_back(b"#SAVd015".to_vec());
        fake.reads.push_back(header(b"PARA", b"", b"#parFAIL#---"));
        let scanner = UsbScanner { bus: 1, address: 2, port: "1.2".into(), interface: 0, endpoint_out: 1, endpoint_in: 0x82 };
        let mut session = Maintenance::new(&mut fake);
        session.acquire().unwrap();
        let before = snapshot(&mut session, &scanner).unwrap();
        let error = apply(&mut session, &before, &PowerChanges { sleep_minutes: Some(30), power_off_minutes: None }).unwrap_err();
        assert!(error.uncertain);
        assert_eq!(fake.writes.iter().filter(|w| w.starts_with(b"PARA")).count(), 1);
    }

    #[test]
    fn capabilities_and_current_reject_invalid_values() {
        let caps = parse_capabilities(b"#SAVRANGd001d120#POFLISTd000d030d060").unwrap();
        assert_eq!(parse_current(b"#SAVd015#POFd030", &caps).unwrap(), [Some(15), Some(30)]);
        assert!(parse_current(b"#SAVd999#POFd030", &caps).is_err());
        assert!(statuses(b"#parFAIL#---").unwrap().2 == Some(*b"FAIL"));
    }

    #[test]
    fn status_header_accepts_repeated_terminator_padding() {
        assert_eq!(statuses(b"#---#---#---#---").unwrap(), (false, None, None));
        assert!(statuses(b"#---#---\0\0\0\0    ").is_ok());
        assert!(statuses(b"#---#nrdBUSY").is_err());
    }

    #[test]
    fn power_cycle_confirmation_accepts_same_macos_usb_address() {
        let note = RecoveryNote { bus: 0, address: 1, port: "2".into() };
        let scanner = UsbScanner { bus: 0, address: 1, port: "2".into(), interface: 0, endpoint_out: 1, endpoint_in: 0x82 };
        assert!(validate_reconnection(&note, &[scanner.clone()]).is_ok());
        assert!(validate_reconnection(&note, &[]).is_err());
        let other_port = UsbScanner { port: "3".into(), ..scanner };
        assert!(validate_reconnection(&note, &[other_port]).is_err());
    }

    #[test]
    fn silent_scanner_gets_no_filler_without_owned_marker() {
        let mut fake = Fake::default();
        let error = ensure_ready_with_timeouts(&mut fake, false, Duration::ZERO, Duration::ZERO).unwrap_err();
        assert!(error.contains("no recovery filler"));
        assert!(!fake.writes.iter().any(|w| w.len() == 64));
    }

    #[test]
    fn owned_interruption_allows_bounded_filler_and_verification() {
        let mut fake = Fake::default();
        fake.reads.extend([
            Vec::new(), Vec::new(), vec![b'x'], Vec::new(),
            b"FIN x0000000".to_vec(), Vec::new(), vec![6], b"FIN x0000000".to_vec(), Vec::new(),
        ]);
        let answer = ensure_ready_with_timeouts(&mut fake, true, Duration::ZERO, Duration::ZERO).unwrap();
        assert!(answer.contains("recovered"));
        assert!(fake.writes.iter().any(|w| w.len() == 64));
    }

    #[test]
    fn usb_device_name_and_bus_address_round_trip() {
        let scanner = UsbScanner { bus: 1, address: 2, port: "1.2".into(), interface: 0, endpoint_out: 1, endpoint_in: 0x82 };
        assert_eq!(usb_device_name(&scanner), "epsonds:libusb:001:002");
        assert_eq!(parse_usb_bus_address(&usb_device_name(&scanner)), Some((1, 2)));
        assert_eq!(parse_usb_bus_address("epsonds:libusb:12:123"), Some((12, 123)));
        assert_eq!(parse_usb_bus_address("net:192.168.1.20"), None);
        assert_eq!(parse_usb_bus_address("epsonds:libusb:1:2:3"), None);
        assert_eq!(parse_usb_bus_address("epsonds:libusb:999:1"), None);
    }

    #[test]
    fn wake_ack_closes_session_with_fin_and_never_sends_filler() {
        let mut fake = Fake::default();
        fake.reads.extend([
            Vec::new(), vec![6], Vec::new(), b"FIN x0000000".to_vec(), Vec::new(),
        ]);
        wake_up_with_timeouts(&mut fake, Duration::from_millis(50), Duration::from_millis(50)).unwrap();
        assert_eq!(fake.writes, vec![b"\x1cX".to_vec(), b"FIN x0000000".to_vec()]);
    }

    #[test]
    fn wake_silence_never_sends_filler_or_fin() {
        let mut fake = Fake::default();
        let error = wake_up_with_timeouts(&mut fake, Duration::ZERO, Duration::ZERO).unwrap_err();
        assert!(error.contains("did not answer"));
        assert_eq!(fake.writes, vec![b"\x1cX".to_vec()]);
    }

    #[test]
    fn wake_unexpected_reply_finishes_cleanly_without_filler() {
        let mut fake = Fake::default();
        fake.reads.extend([
            Vec::new(), vec![b'N'], Vec::new(), b"FIN x0000000".to_vec(), Vec::new(),
        ]);
        let error = wake_up_with_timeouts(&mut fake, Duration::from_millis(50), Duration::from_millis(50)).unwrap_err();
        assert!(error.contains("unexpected reply"));
        assert_eq!(fake.writes, vec![b"\x1cX".to_vec(), b"FIN x0000000".to_vec()]);
    }

    #[test]
    fn back_page_parity_matches_feed_direction() {
        assert!(crate::is_back_page(1, true));
        assert!(!crate::is_back_page(2, true));
        assert!(!crate::is_back_page(1, false));
        assert!(crate::is_back_page(2, false));
    }
}
