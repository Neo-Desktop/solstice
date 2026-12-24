//! The System/38 machine's channel: the devices behind the OU tasks of the IMPI processor run
//! as `Arch::S38` (`solstice_cpu_impi::system::Channel`).  The processor's OU procedure hands
//! each operation block here; [`S38Channel`] gives it to the unit its OU number names.
//!
//! * OU 01, the **SCA** (system control adapter: the operator/service panel's adapter, the
//!   S/38's counterpart of the AS/400's service processor; SC21-9037-03 p.9-6): [`Sca`].  Its
//!   commands (01 write RAM2 ... 44 terminate routine) are named there and not described; each
//!   one SM1 and the VMC send is taken as their code uses its answer.  What the panel's lights
//!   show ([`Lights`]) the SCA reads from the processor: a Terminate Immediately's code at the
//!   check stop is the indicator code on the numbered lights.
//! * OU 02, the **console** (the system console, the display SM1's console IOM drives):
//!   [`Console`].  Every FOB reaches its [`Screen`]: `s38_console`'s device carries out the
//!   console's commands; with no display attached the [`TraceScreen`] logs the FOB and its data
//!   (hex and EBCDIC) and every FOB completes.
//!
//! The OU numbers and the FOB layout are SC21-9037-03's (p.7-9, 7-17..7-20, 9-6); console = OU
//! 02, write = command 01 and the data length in FOB +E..F are what SM1's console IOM sends.

use solstice_cpu_impi::address::VirtualAddress;
use solstice_cpu_impi::system::{Bstat, Bus, BusFault, BusIo, BusOp, Channel, ChannelIo, ChannelStop, Completion, Fob, FobEnd};
use solstice_formats::ebcdic::cp037_decode;

/// The SCA's operational unit number (SC21 p.9-6).
pub const SCA_OU: u8 = 0x01;
/// The console's operational unit number (the one SM1 uses).
pub const CONSOLE_OU: u8 = 0x02;
/// The console's partner port, the unit SM1 sends a Cancel (4C) to.
pub const CONSOLE_PARTNER_OU: u8 = 0x03;

/// A FOB's data as a device sees it: the command, the data address and the bytes there, the
/// command/response field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FobData {
    /// The FOB's own address (its +E..F takes a read's byte count).
    pub at: VirtualAddress,
    pub ou: u8,
    pub command: u8,
    /// The FOB's control byte (+1): X'80' end of program, X'08' set data address, X'04' page
    /// chaining (the data address then names an ALE stack).
    pub control: u8,
    pub address: VirtualAddress,
    pub bytes: Vec<u8>,
    pub command_response: [u8; 6],
}

impl FobData {
    /// Control bit 5: the data address names an ALE stack (page chaining).
    pub fn page_chaining(&self) -> bool {
        self.control & 0x04 != 0
    }

    /// The FOB's data: `+E..F`'s halfword bytes at its data address when the FOB sets one, none
    /// otherwise.  SM1's console IOM puts a write's data length there and the OU returns a
    /// read's byte count there; taken for the consoles only (SM1's SCA and 72MD FOBs use those
    /// bytes otherwise: each unit reads its own data).
    fn of(fob: &Fob, io: &mut dyn ChannelIo) -> Result<FobData, ChannelStop> {
        let cr = fob.command_response();
        let eager = matches!(fob.ou(), 0x02 | 0x03);
        let n = if eager && fob.sets_data_address() && fob.writes() { u16::from_be_bytes([cr[4], cr[5]]) as usize } else { 0 };
        let bytes = if n == 0 { Vec::new() } else { io.read(fob.data(), n)? };
        Ok(FobData { at: fob.0.at, ou: fob.ou(), command: fob.command(), control: fob.0.control(), address: fob.data(), bytes, command_response: cr })
    }

    /// `hex 'text'`: the bytes in hex and as EBCDIC (cp037), unprintables as '.'.
    pub fn text(&self) -> String {
        let shown: String = cp037_decode(&self.bytes).chars().map(|c| if c.is_control() { '.' } else { c }).collect();
        let hex: String = self.bytes.iter().map(|b| format!("{b:02x}")).collect();
        format!("{hex} '{shown}'")
    }
}

/// What the console does with a FOB: the seam between the S/38 console's commands (its write
/// stream and reads, `s38_console`) and a display the operator sees
/// ([`DisplayScreen`]: the console device whose buffer the system shows to a TN5250 client).
pub trait Screen: Send {
    /// FOB `fob` reached the console: its status for the ORE, or pending (a read waiting for
    /// the operator); an access to the FOB's data address that faults is the OU task's
    /// exception (`ChannelIo::write`'s error), as for every unit.
    fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<FobEnd, ChannelStop>;
    /// The pending FOB `fob`: its status once the device ended it.
    fn poll(&mut self, _fob: &FobData, _io: &mut dyn ChannelIo) -> Result<Option<Bstat>, ChannelStop> {
        Ok(None)
    }
    /// Whether the display ended a pending read, or wants its attention reported, since the
    /// last look (the channel's I/O event, `Channel::take_event`).
    fn take_event(&mut self) -> bool {
        false
    }
}

/// A screen that writes each FOB to the trace (hex and EBCDIC) and the operator log (EBCDIC),
/// and completes it: the console until its protocol is decoded.
#[derive(Clone, Copy, Debug, Default)]
pub struct TraceScreen;

impl Screen for TraceScreen {
    fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<FobEnd, ChannelStop> {
        if io.tracing() {
            io.trace(&format!(
                "CONSOLE OU {:02X} FOB command {:02X} data {} ({} bytes) cmd/resp {}: {}",
                fob.ou,
                fob.command,
                fob.address,
                fob.bytes.len(),
                fob.command_response.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                fob.text()
            ));
        }
        if !fob.bytes.is_empty() {
            let shown: String = cp037_decode(&fob.bytes).chars().map(|c| if c.is_control() { '.' } else { c }).collect();
            io.operator(&format!("CONSOLE (OU {:02X} command {:02X}): '{}'", fob.ou, fob.command, shown.trim_end()));
        }
        Ok(FobEnd::Complete(Bstat::COMPLETE))
    }
}

/// A screen that hands each FOB to a callback (a test, an instrument).
pub struct CallbackScreen<F: FnMut(&FobData) -> Bstat + Send>(pub F);

impl<F: FnMut(&FobData) -> Bstat + Send> Screen for CallbackScreen<F> {
    fn fob(&mut self, fob: &FobData, _io: &mut dyn ChannelIo) -> Result<FobEnd, ChannelStop> {
        Ok(FobEnd::Complete((self.0)(fob)))
    }
}

/// The console unit: every FOB to its screen.
pub struct Console {
    pub screen: Box<dyn Screen>,
}

impl Default for Console {
    fn default() -> Self {
        Console { screen: Box::new(TraceScreen) }
    }
}

/// The SCA: the commands SM1 and the VMC send it, each taken as their code uses its answer.
#[derive(Clone, Debug, Default)]
pub struct Sca {
    /// RAM2, the store commands 01 and 02 write and read: 64 KB, zero at power on (a stand-in:
    /// its size and contents are not documented).
    pub ram2: Vec<u8>,
    /// The RAM2 transfers made: (command, RAM2 address, length).
    pub ram2_log: Vec<(u8, u16, usize)>,
    /// The 21 commands taken: (command/response, the data's first page).
    pub c21: Vec<([u8; 6], Vec<u8>)>,
    /// The 34 commands taken (command/response).
    pub c34: Vec<[u8; 6]>,
    /// The rotary switches command 12 reads (two bytes, both 00 unless the boot sets them; the
    /// width is chosen here).
    pub switches: [u8; 2],
    /// An attention the SCA owes the channel: a power-control overlay call has ended
    /// ([`Sca::POWER_CONTROL`]).
    pub attention: bool,
    /// The system asked the SCA to power it off ([`Sca::POWER_OFF`]), not yet taken by the run.
    pub power_off: bool,
    /// The IOCE overlay's attachment of I/O processors (the 9332/9335 subsystem's start-up).
    pub ioce: Ioce,
}

/// The SCA's IOCE overlay as the VMC's 9332/9335 start-up calls it: command 34 with no data,
/// cmd/resp `08 05 45` (start an IOP), `08 01 46` (its attachment status), `08 02 46` (write it
/// an 80-byte block), each with its parameters at RAM2 X'1800': byte 0 the IOP's MCR byte +1,
/// byte 1 the request.  The status call leaves the status after the eight parameter bytes, at
/// X'1808', where the start-up reads each unit's bit at the {byte, bit} the IOP's description
/// gives it.
#[derive(Clone, Debug, Default)]
pub struct Ioce {
    /// The status an IOP reports, by (its MCR byte +1, the status call's request byte); an IOP
    /// with none declared leaves RAM2 as it is (no unit attached).
    pub status: Vec<((u8, u8), Vec<u8>)>,
    /// The IOPs started: (MCR byte +1, request).
    pub started: Vec<(u8, u8)>,
    /// The blocks written: ((MCR byte +1, request), the 80 bytes).
    pub writes: Vec<((u8, u8), Vec<u8>)>,
}

impl Ioce {
    /// Command 34's cmd/resp A-C for the three calls.
    pub const START: [u8; 3] = [0x08, 0x05, 0x45];
    pub const STATUS: [u8; 3] = [0x08, 0x01, 0x46];
    pub const WRITE: [u8; 3] = [0x08, 0x02, 0x46];

    /// The call `cr` with RAM2 `ram2`, when it is one of the three; `false` otherwise.
    fn call(&mut self, cr: &[u8; 6], ram2: &mut [u8]) -> bool {
        let key = (ram2[0x1800], ram2[0x1801]);
        let call = [cr[0], cr[1], cr[2]];
        if call == Self::START {
            self.started.push(key);
        } else if call == Self::STATUS {
            if let Some((_, st)) = self.status.iter().find(|(k, _)| *k == key) {
                ram2[0x1808..0x1908].fill(0);
                ram2[0x1808..0x1808 + st.len()].copy_from_slice(st);
            }
        } else if call == Self::WRITE {
            self.writes.push((key, ram2[0x1804..0x1854].to_vec()));
        } else {
            return false;
        }
        true
    }
}

impl Sca {
    /// SC21 p.9-6: 0C "Start up".
    pub const START_UP: u8 = 0x0C;
    /// SC21 p.9-6: 01 "Write RAM2", 02 "Read RAM2".
    pub const WRITE_RAM2: u8 = 0x01;
    pub const READ_RAM2: u8 = 0x02;
    /// SC21 p.9-6: 12 "Read rotary switches".
    pub const READ_SWITCHES: u8 = 0x12;
    pub const SENSE: u8 = 0x0A;
    pub const READ_IOC: u8 = 0x2A;
    /// SC21 p.9-6: 21, named without a meaning.
    pub const C21: u8 = 0x21;
    /// SC21 p.9-6: 34, named without a meaning.
    pub const C34: u8 = 0x34;
    /// Command 34's cmd/resp byte C for the SCA's power-controller overlay: the VMC's SCA IOM
    /// calls it for MODCD power on (cmd/resp `08 01 23`) and then waits for an attention (its
    /// X'84' message), not on the ORE's status alone.
    pub const POWER_CONTROL: u8 = 0x23;
    /// Command 34's cmd/resp bytes A..B for the power-controller overlay's entry at RAM1 X'0800':
    /// the system's power off.  The VMC's termination (task RTMPT2) calls it last at a
    /// PWRDWNSYS, after the TERMINATION DISPLAY.  Taken as the power off its place suggests
    /// (entries X'0801' and X'0802' power a unit on or off).  It is the VMC's next few
    /// instructions after the call that end in TI 0821: the power is taken to go at the call.
    pub const POWER_OFF: [u8; 2] = [0x08, 0x00];
    /// Command 34's cmd/resp byte C for the SCA's RAM-load overlay (with a data address).
    pub const RAM_LOAD: u8 = 0x43;

    /// [`Sca::fob`] for a unit test of another module.
    #[cfg(test)]
    pub(crate) fn fob_for_test(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        self.fob(fob, io)
    }

    /// SC21-9037-03 p.9-6 lists the SCA's command codes (01 write RAM2, 02 read RAM2, 04 reset,
    /// 0C start up, 12 read rotary switches, 19, 1C, 21, 2A, 2C, 34, 44) and defines none of
    /// them.  Each one SM1 sends is taken as SM1's own code uses its answer, and recorded; any
    /// other stops the run, named.
    fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        if fob.command == Self::START_UP {
            // SM1's nucleus sends start up with no data address and tests only BSTAT byte E =
            // 01 (else TI); it never reads the command/response bytes back.  Completed, as that
            // use asks.
            if io.tracing() {
                io.trace(&format!("SCA OU 01: start up (0C), cmd/resp {}: completed (a stub: SM1 tests only BSTAT)", fob.command_response.iter().map(|b| format!("{b:02x}")).collect::<String>()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::SENSE && fob.control & 0x08 != 0 {
            // 0A: not on SC21 p.9-6's list of SCA commands; it is the sense command of the 62PC
            // and the 72MD on this channel, so taken as a sense here too.  The VMC's SCA IOM
            // sends it in its start-up chain (data address from its parameter block +0C) and
            // tests only the ORE's status after it.  Eight bytes of zeros, no condition (a
            // stand-in).
            io.write(fob.address, &[0u8; 8])?;
            if io.tracing() {
                io.trace(&format!("SCA OU 01: sense (0A): 8 bytes of zeros to {} (a stand-in sense)", fob.address));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::C34 && fob.control & 0x08 != 0 && fob.command_response[2] == Self::RAM_LOAD {
            // 34 with a data address, running the SCA's RAM-load overlay (cmd/resp 08 00 43):
            // the VMC's SCA IOM sends it when MODCD powers the 3430 on, after RAM2 X'1800' = 1A
            // 00 00 00 D2 E8 ..: believed a microcode load of X'D2E8' bytes into the unit's
            // adapter.  Taken, the data left unread (a stand-in: no effect but the result)
            self.c34.push(fob.command_response);
            if self.ram2.is_empty() {
                self.ram2 = vec![0; 0x10000];
            }
            // RAM2 X'1800' = 0000 at the end, as the magnetic-media overlay's caller wants: with
            // the parameters left there the VMC logs the load as failed
            self.ram2[0x1800..0x1802].copy_from_slice(&[0, 0]);
            if io.tracing() {
                io.trace(&format!("SCA OU 01: command 34 with data {} (cmd/resp {}): the RAM-load overlay, taken", fob.address, fob.command_response.iter().map(|b| format!("{b:02x}")).collect::<String>()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::READ_IOC && fob.control & 0x08 != 0 {
            // 2A "read IOC LSR/data store" (SC21 p.9-6; operands and result not described).
            // The VMC's SCA IOM ends its start-up chain with it (cmd/resp 00 D8 01 ..) into its
            // info block +18; no instruction reads those bytes up to the VMC's stop.  Zeros, 8
            // bytes per byte C (a stand-in, unconstrained).
            let n = 8 * fob.command_response[2].max(1) as usize;
            io.write(fob.address, &vec![0u8; n])?;
            if io.tracing() {
                io.trace(&format!("SCA OU 01: read IOC LSR/data store (2A) {:02x}{:02x}: {n} bytes of zeros to {} (a stand-in)", fob.command_response[0], fob.command_response[1], fob.address));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::READ_SWITCHES {
            // 12 "read rotary switches" (p.9-6): the panel's switches, as two bytes at the data
            // address (their width chosen here)
            io.write(fob.address, &self.switches)?;
            if io.tracing() {
                io.trace(&format!("SCA OU 01: read rotary switches (12): {:02x}{:02x} to {}", self.switches[0], self.switches[1], fob.address));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::C34 && fob.control & 0x08 == 0 {
            if self.ram2.is_empty() {
                self.ram2 = vec![0; 0x10000];
            }
            if self.ioce.call(&fob.command_response, &mut self.ram2) {
                self.c34.push(fob.command_response);
                if io.tracing() {
                    io.trace(&format!("SCA OU 01: command 34, cmd/resp {}: the IOCE overlay, IOP {:02X} request {:02X}", fob.command_response.iter().map(|b| format!("{b:02x}")).collect::<String>(), self.ram2[0x1800], self.ram2[0x1801]));
                }
                return Ok(Bstat::COMPLETE);
            }
            // 34: listed on p.9-6 without a meaning; SM1 sends it with no data right after
            // loading an overlay into RAM1 at X'0800' (command 21) and its parameters into RAM2
            // (X'1800'): cmd/resp 08 02 24 .. (start-up), 08 08 .. (MDI).  Taken as "run the
            // overlay" (the reading SM1's use suggests), completed, recorded; no effect modelled
            self.c34.push(fob.command_response);
            // the power-controller overlay: its entry X'0800' powers the system off; any other
            // call ends with an attention (a stand-in: the overlay is taken to power the unit and
            // say so at once)
            if fob.command_response[2] == Self::POWER_CONTROL {
                if fob.command_response[..2] == Self::POWER_OFF {
                    // the power goes at the call: the lap ends here, before the VMC's next
                    // instruction (which, the power still on, is its TI 0821)
                    self.power_off = true;
                    io.end_lap();
                    if io.tracing() {
                        io.trace("SCA OU 01: command 34, cmd/resp 080023: the power-controller overlay's power off");
                    }
                } else {
                    self.attention = true;
                }
            }
            // the IOC-load overlay run as a high-level function, with no data address: the
            // native IOM's vary-on of a work station controller (#TPNIOCI) has the SCA prepare
            // the controller's IOC, entries X'0800' and X'0802', and tests the result's first
            // halfword for X'0080' (anything else fails the vary-on).  The controller is the
            // emulator's (s38_wsc): nothing is loaded, the result is X'0080' [I].
            let ioc = fob.command_response[2] == Self::RAM_LOAD && matches!(fob.command_response[..2], [0x08, 0x00] | [0x08, 0x02]);
            if ioc {
                if self.ram2.is_empty() {
                    self.ram2 = vec![0; 0x10000];
                }
                self.ram2[0x1800..0x1802].copy_from_slice(&[0x00, 0x80]);
            }
            // The SCA's magnetic-media overlay (RAM1 X'0800', its text starting 54 D3 B1 D5) run
            // with cmd/resp 08 02: SM1's DASD start-up then wants RAM2 X'1800' = 0000
            // (completion) and ten halfwords whose average p gives 10,050,000 / p * 60 / 100
            // within 3,047..3,203: the 62PC's 3,125 rpm, so p is taken to be the revolution
            // period in ~10 us units.  Answered: 0000, then the period X'078A' = 1,930 (19.2 ms)
            // -- a stand-in chosen inside the code's window.
            let mag = self.c21.last().is_some_and(|(_, d)| d.starts_with(&[0x54, 0xD3, 0xB1, 0xD5]));
            if mag && fob.command_response[..2] == [0x08, 0x02] {
                if self.ram2.is_empty() {
                    self.ram2 = vec![0; 0x10000];
                }
                self.ram2[0x1800..0x1802].copy_from_slice(&[0, 0]);
                for k in 0..12 {
                    self.ram2[0x1802 + 2 * k..0x1804 + 2 * k].copy_from_slice(&0x078Au16.to_be_bytes());
                }
            }
            if io.tracing() {
                io.trace(&format!(
                    "SCA OU 01: command 34, cmd/resp {}: taken ({})",
                    fob.command_response.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                    if mag {
                        "the magnetic-media overlay's index-period measure: RAM2 X'1800' = 0000 078A 078A ..."
                    } else if ioc {
                        "a work station controller's IOC prepared: RAM2 X'1800' = 0080"
                    } else {
                        "run the RAM1 overlay; no effect modelled"
                    }
                ));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::C21 {
            // 21: listed on p.9-6 without a meaning: taken as load RAM1 (SM1 sends an SCA
            // overlay's text with it).  A-B the RAM address, C-D the length in doublewords less
            // one (`011F` = 2,304 bytes of an overlay's 2,320-byte text, as SM1's use suggests);
            // the data recorded, completed (no effect modelled)
            let r = fob.command_response;
            let (at, n) = (u16::from_be_bytes([r[0], r[1]]), (usize::from(u16::from_be_bytes([r[2], r[3]])) + 1) * 8);
            let data = io.read(fob.address, n)?;
            self.c21.push((r, data.clone()));
            if io.tracing() {
                io.trace(&format!("SCA OU 01: command 21 X'{at:04X}' {n} bytes from {} (cmd/resp {}): taken; first bytes {}", fob.address, r.iter().map(|b| format!("{b:02x}")).collect::<String>(), data.iter().take(16).map(|b| format!("{b:02x}")).collect::<String>()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::WRITE_RAM2 || fob.command == Self::READ_RAM2 {
            // cmd/resp A-B = the RAM2 address, C-D = the length in doublewords less one: SM1's
            // save of X'1000' (`01FF` = 4,096 bytes) ends exactly where its overlay buffer
            // begins (DD1200 + X'1000' = DD2200), and the start-up's X'1800' read (`0005` = 48
            // bytes) covers the ten samples it then averages (the reading chosen here)
            let r = fob.command_response;
            let (at, n) = (u16::from_be_bytes([r[0], r[1]]), (usize::from(u16::from_be_bytes([r[2], r[3]])) + 1) * 8);
            if self.ram2.is_empty() {
                self.ram2 = vec![0; 0x10000];
            }
            let range = usize::from(at)..(usize::from(at) + n).min(0x10000);
            if fob.command == Self::READ_RAM2 {
                io.write(fob.address, &self.ram2[range])?;
            } else {
                let data = io.read(fob.address, range.len())?;
                if io.tracing() {
                    let changed: Vec<String> = data.iter().zip(&self.ram2[range.clone()]).enumerate().filter(|(_, (n, o))| n != o).map(|(i, (n, _))| format!("{:04X}={n:02x}", usize::from(at) + i)).collect();
                    io.trace(&format!("SCA OU 01: RAM2 bytes changed by the write: {}", if changed.is_empty() { "none".into() } else { changed.join(" ") }));
                }
                self.ram2[range].copy_from_slice(&data);
            }
            self.ram2_log.push((fob.command, at, n));
            if io.tracing() {
                io.trace(&format!("SCA OU 01: {} RAM2 X'{at:04X}' {n} bytes {} {}", if fob.command == Self::READ_RAM2 { "read" } else { "write" }, if fob.command == Self::READ_RAM2 { "to" } else { "from" }, fob.address));
            }
            return Ok(Bstat::COMPLETE);
        }
        Err(ChannelStop(format!("SCA (OU 01) command {:02X} (cmd/resp {}, data {}): not modelled (SC21 p.9-6 names the SCA's commands, not what they do)", fob.command, fob.command_response.iter().map(|b| format!("{b:02x}")).collect::<String>(), fob.address)))
    }
}

/// The last commands a unit took, for a test or a debugger to read: at most
/// [`CommandLog::KEPT`], the oldest dropped as a new one comes, and the count of every command
/// taken.  A unit takes a command for every disk operation, so a log that kept them all would
/// grow with the run (#391).  It is not state: a snapshot leaves it out, and a resume starts it
/// empty.
#[derive(Clone, Debug)]
pub struct CommandLog<T> {
    recent: std::collections::VecDeque<T>,
    taken: u64,
}

impl<T> Default for CommandLog<T> {
    fn default() -> Self {
        CommandLog { recent: std::collections::VecDeque::new(), taken: 0 }
    }
}

impl<T> CommandLog<T> {
    /// The most commands kept.
    pub const KEPT: usize = 64;

    pub fn push(&mut self, command: T) {
        if self.recent.len() == Self::KEPT {
            self.recent.pop_front();
        }
        self.recent.push_back(command);
        self.taken += 1;
    }

    /// The commands kept, oldest first.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator {
        self.recent.iter()
    }

    /// How many are kept: at most [`CommandLog::KEPT`].
    pub fn len(&self) -> usize {
        self.recent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.recent.is_empty()
    }

    /// How many commands were taken since power on (or the resume), kept or not.
    pub fn taken(&self) -> u64 {
        self.taken
    }

    pub fn last(&self) -> Option<&T> {
        self.recent.back()
    }
}

impl<T: PartialEq, const N: usize> PartialEq<[T; N]> for CommandLog<T> {
    fn eq(&self, other: &[T; N]) -> bool {
        self.recent.iter().eq(other.iter())
    }
}

/// OU 00, the channel itself: SM1's init task builds its OU task first and names it CHANNEL.
/// Its commands are not documented; a command with no data address is taken, recorded and
/// completed (no effect modelled), anything else stops.
#[derive(Clone, Default)]
pub struct ChannelUnit {
    /// The last commands taken: (command, command/response).
    pub commands: CommandLog<(u8, [u8; 6])>,
    /// The polls (22) held.
    pub polls: usize,
    /// The console whose System Request the poll reports as an attention of OU X'02'.
    pub console: Option<std::sync::Arc<std::sync::Mutex<crate::s38_console::ConsoleDevice>>>,
    /// Attentions not yet reported, oldest first: (OU, cmd/resp F).
    pub attentions: std::collections::VecDeque<(u8, u8)>,
}

impl std::fmt::Debug for ChannelUnit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelUnit").field("commands", &self.commands).field("polls", &self.polls).finish()
    }
}

impl ChannelUnit {
    pub const OU: u8 = 0x00;
    /// 22: SM1's CHANNEL IOM sends it again after every completion and classifies cmd/resp
    /// C..F (C bit X'40' off: nothing there): taken as a wait for a channel attention.  It is
    /// held pending until a unit raises one (the hardware must hold it or take time, or the
    /// IOM's task starves its equal-priority peers).
    pub const POLL: u8 = 0x22;

    /// An attention to report: the console's System Request, as cmd/resp C..F = CB 00 02 02.
    /// SM1's CHANNEL IOM classes byte C X'CB' as an attention; its handler finds the OU in byte
    /// E in the OU table and sends that OU's IOM a message keyed X'84' when F has X'02' (else
    /// X'10'), X'84' being the key that ends the console IOM's wait in its read.  That the
    /// console's attention is System Request is the reading chosen here.
    fn attention(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Option<Bstat>, ChannelStop> {
        // a unit's attention in the console's form with its own OU (cmd/resp E taken to name
        // the OU): F X'02' routes it to the OU's IOM, the rest of F is the unit's
        // (S38Channel::fob)
        // the attention is taken only once it is written: a write that faults (a page not in
        // main storage) leaves it for the poll asked again after the page-in
        if let Some(&(ou, f)) = self.attentions.front() {
            io.write(fob.at + 0xC, &[0xCB, 0x00, ou, f])?;
            self.attentions.pop_front();
            if io.tracing() {
                io.trace(&format!("CHANNEL OU 00: poll (22) ends: an attention of OU {ou:02X}, cmd/resp C..F CB 00 {ou:02X} {f:02X}"));
            }
            return Ok(Some(Bstat::COMPLETE));
        }
        let Some(c) = &self.console else { return Ok(None) };
        if !c.lock().is_ok_and(|mut d| d.take_attention()) {
            return Ok(None);
        }
        if let Err(e) = io.write(fob.at + 0xC, &[0xCB, 0x00, 0x02, 0x02]) {
            // not reported yet: the System Request stays owed
            if let Ok(mut d) = c.lock() {
                d.attention = true;
            }
            return Err(e);
        }
        if io.tracing() {
            io.trace("CHANNEL OU 00: poll (22) ends: an attention of OU 02 (System Request), cmd/resp C..F CB 00 02 02");
        }
        Ok(Some(Bstat::COMPLETE))
    }

    fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<FobEnd, ChannelStop> {
        let cr: String = fob.command_response.iter().map(|b| format!("{b:02x}")).collect();
        if fob.command == Self::POLL && fob.control & 0x08 == 0 {
            if let Some(b) = self.attention(fob, io)? {
                return Ok(FobEnd::Complete(b));
            }
            self.polls += 1;
            if io.tracing() && self.polls == 1 {
                io.trace(&format!("CHANNEL OU 00: poll (22), cmd/resp {cr}: held pending (no attention)"));
            }
            return Ok(FobEnd::Pending);
        }
        if fob.control & 0x08 != 0 {
            return Err(ChannelStop(format!("CHANNEL OU 00: command {:02X} with a data address {} (cmd/resp {cr}): not modelled", fob.command, fob.address)));
        }
        self.commands.push((fob.command, fob.command_response));
        if io.tracing() {
            io.trace(&format!("CHANNEL OU 00: command {:02X}, cmd/resp {cr}: taken (no data; not interpreted)", fob.command));
        }
        Ok(FobEnd::Complete(Bstat::COMPLETE))
    }
}

/// The 62PC drives: up to six, at the OUs MCR Update accepts a 62PC on ([`Disk::OUS`]: the
/// MCR's 62PC0101 at OU X'11', registers 10/11 and 15/17; SM1's storage management addresses
/// OU X'51', taken to be the 62PC's second unit: modifier 1 at the 62PC's position, as the 3430
/// at X'52' is at the 72MD's).  Their commands are device dependent (SC21 p.7-18) and not
/// documented: each is modelled only as SM1 issues it and checks it, every FOB traced; anything
/// not yet seen stops the run.  Drives 3-6 are modelled as drives 1 and 2 are; their I/O
/// registers are the ones the AOB before each FOB loads, as for those two.
#[derive(Clone, Debug, Default)]
pub struct Disk {
    /// The last commands taken: (OU, command, command/response).
    pub commands: CommandLog<(u8, u8, [u8; 6])>,
    /// The drives' images, drive n at index n - 1 (at OU [`Disk::OUS`]`[n - 1]`, file
    /// `storage/62PCn.img`).  Drive 1 `None`: a blank drive, reads give zeros.  Drive 2 `None`:
    /// no second drive, and OU X'51' takes only the commands that move no data (control, 29,
    /// sense), as SM1 issues them whether or not the drive is there; drive 6 `None` with drive 5
    /// declared, the same at OU X'50' ([`Disk::has`]).  Drives 3-6 otherwise `None`: no drive,
    /// and their OUs are no unit's: a command to one stops the run as an unknown OU's.
    pub drives: [Option<DiskImage>; Disk::DRIVES],
}

/// A 62PC drive image: every sector as its 8-byte ID, its 8-byte header and its 512 data bytes,
/// in cylinder, head, sector order (cylinder 0 head 0 sector 0 first).
///
/// The geometry is the device-type table SM1's and the VMC's storage management share (its
/// first entry, `0001 0166 0160 20 0B .. 0001EC40`): 358 cylinders, 11 heads, 32 sectors per
/// track, 126,016 sectors = 64.5 MB (SM1 divides by the X'20' and X'0B' bytes).  The image adds
/// cylinders 358 and 359 (chosen here: a CE cylinder and room up to Pack Scan's limit X'168' =
/// 360).  The 8-byte sector header: G580-0237-1 p.44 (the attachment's "8-byte header data
/// block"); its contents zero on a new image (a stand-in).
#[derive(Clone, Debug)]
pub struct DiskImage {
    pub path: Option<std::path::PathBuf>,
    pub bytes: Vec<u8>,
    /// The file at `path`, held while the machine has the drive ([`HeldFile`]).
    pub held: Option<HeldFile>,
}

/// A drive's image file, held open with the host's exclusive lock taken for as long as the
/// machine has the drive, and its writes made through it.  The lock is the file's, whatever name
/// it was opened by, so another run that reaches the same file -- through a hard or symbolic link,
/// or another mount -- is refused it, as a diskette in a drive is ([`Diskette::open`]); it goes
/// when the last clone is dropped, or the process ends.  A file system that takes no lock
/// (some NFS and FUSE mounts) holds the file without one, and [`HeldFile::note`] says so.
#[derive(Clone, Debug)]
pub struct HeldFile {
    file: std::sync::Arc<std::fs::File>,
    /// Set when the file system takes no lock: the line for the trace.
    pub note: Option<String>,
}

impl HeldFile {
    /// The file at `path` held: opened to read and write (to read only when it cannot be
    /// written, and then a write fails as it did), its lock taken.  Refused, `WouldBlock`, when
    /// another run holds it.
    pub fn hold(path: &std::path::Path) -> std::io::Result<HeldFile> {
        use solstice_host::fs::{try_lock_exclusive, LockAttempt};
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path).or_else(|_| std::fs::File::open(path))?;
        let note = match try_lock_exclusive(&file) {
            LockAttempt::Taken => None,
            LockAttempt::Held => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    format!("{}: in use: another run holds it (by this name or another: a link, another mount); give this run its own machine directory, or stop that run", path.display()),
                ))
            }
            LockAttempt::Unsupported(e) => Some(format!("{}: its file system takes no lock ({e}): another run on the same file is not refused", path.display())),
        };
        Ok(HeldFile { file: std::sync::Arc::new(file), note })
    }

    /// `bytes` written at byte `at` of the file.
    pub fn write_at(&self, at: u64, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::{Seek, SeekFrom, Write};
        let mut f: &std::fs::File = &self.file;
        f.seek(SeekFrom::Start(at))?;
        f.write_all(bytes)
    }

    /// The file's length set to `len`.
    pub fn set_len(&self, len: u64) -> std::io::Result<()> {
        self.file.set_len(len)
    }

    /// The open file.
    pub fn file(&self) -> &std::fs::File {
        &self.file
    }
}

impl DiskImage {
    pub const CYLINDERS: usize = 360;
    pub const HEADS: usize = 11;
    pub const SECTORS: usize = 32;
    pub const HEADER: usize = 8;
    pub const DATA: usize = 512;
    /// The sector's 8-byte ID field (G580-0237-1 p.44: the attachment's "8-byte ID block"),
    /// read by command 12 and written by 11: byte 4 the flags (X'02', X'08', X'10' tested by
    /// ASI's scan: defects and alternates), byte 5 the sector byte, bytes 6-7 the address bytes
    /// 13-14.
    pub const ID: usize = 8;
    pub const ID_AT: usize = 0;
    pub const HEADER_AT: usize = Self::ID;
    pub const DATA_AT: usize = Self::ID + Self::HEADER;
    pub const SECTOR_BYTES: usize = Self::ID + Self::HEADER + Self::DATA;
    pub const BYTES: usize = Self::CYLINDERS * Self::HEADS * Self::SECTORS * Self::SECTOR_BYTES;

    /// The header a formatted, never-written sector carries: bytes 0-2 X'0000FA', which SM1's
    /// storage management takes as an empty page and zero-fills; bytes 3-7 zero.  That a new
    /// drive's factory format leaves exactly this is a stand-in.
    pub const FRESH_HEADER: [u8; 8] = [0x00, 0x00, 0xFA, 0, 0, 0, 0, 0];

    /// A new drive as the factory leaves it: every sector formatted, [`Self::FRESH_HEADER`],
    /// data zero.
    pub fn fresh() -> DiskImage {
        let mut bytes = vec![0u8; Self::BYTES];
        for sector in bytes.chunks_mut(Self::SECTOR_BYTES) {
            sector[Self::HEADER_AT..Self::HEADER_AT + Self::HEADER].copy_from_slice(&Self::FRESH_HEADER);
        }
        DiskImage { path: None, bytes, held: None }
    }

    /// The image at `path`, made when it does not exist as an unformatted drive: every byte
    /// zero, sparse.  ([`Self::fresh`]'s FA headers made start-up read sector 3 as an empty page
    /// of an existing segment, which storage management logs as an error and ASI ends with
    /// 0282; a zero drive fails start-up and leaves pending initializations, ASI's path for a
    /// new 62PC-1.)
    ///
    /// The file is held while the drive is ([`HeldFile`]): refused, `WouldBlock`, when another run
    /// holds it, before anything is written to it.
    pub fn open(path: &std::path::Path) -> std::io::Result<DiskImage> {
        use std::io::Read;
        if !path.exists() {
            std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        }
        let held = HeldFile::hold(path)?;
        if held.file().metadata()?.len() < Self::BYTES as u64 {
            // a new or short file (an empty one declares a new drive): grown, the new part zero
            held.set_len(Self::BYTES as u64)?;
        }
        let mut bytes = Vec::with_capacity(Self::BYTES);
        std::fs::File::open(path)?.read_to_end(&mut bytes)?;
        bytes.resize(Self::BYTES, 0);
        Ok(DiskImage { path: Some(path.to_path_buf()), bytes, held: Some(held) })
    }

    /// The byte offset of sector `s` of head `h` of cylinder `c`, when it exists.
    pub fn offset(c: usize, h: usize, s: usize) -> Option<usize> {
        (c < Self::CYLINDERS && h < Self::HEADS && s < Self::SECTORS).then(|| ((c * Self::HEADS + h) * Self::SECTORS + s) * Self::SECTOR_BYTES)
    }

    /// The address in FOB bytes 12-14 (as the 62PC's address-selection service panel lays it
    /// out: `XSSSSSSX XXHHHHXC CCCCCCCC`): (cylinder, head, sector).
    pub fn address(b12: u8, b13: u8, b14: u8) -> (usize, usize, usize) {
        let s = usize::from(b12 >> 1 & 0x3F);
        let h = usize::from(b13 >> 2 & 0x0F);
        let c = usize::from(b13 & 1) << 8 | usize::from(b14);
        (c, h, s)
    }

    /// The ID field of the sector at byte offset `o` for (c, h, s): as written, or, when never
    /// written (all zero: a new image), the factory's -- the sector's own address, flags 0 (no
    /// defect, no alternate).  Bytes 5-7 are what ASI's scan requires; bytes 0-4 zero are a
    /// stand-in (a drive with no factory defects).
    pub fn id(&self, o: usize, c: usize, h: usize, s: usize) -> [u8; 8] {
        let stored: [u8; 8] = self.bytes[o + Self::ID_AT..o + Self::ID_AT + Self::ID].try_into().expect("8 bytes");
        if stored != [0; 8] {
            return stored;
        }
        [0, 0, 0, 0, 0, (s as u8) << 1, (h as u8) << 2 | (c >> 8) as u8, c as u8]
    }

    /// The next sector after (c, h, s): along the track, then the heads, then the cylinders.
    pub fn next(c: usize, h: usize, s: usize) -> (usize, usize, usize) {
        if s + 1 < Self::SECTORS {
            (c, h, s + 1)
        } else if h + 1 < Self::HEADS {
            (c, h + 1, 0)
        } else {
            (c + 1, 0, 0)
        }
    }

    /// Bytes stored back to the image file at `at`.
    pub fn persist(&self, at: usize, n: usize) -> std::io::Result<()> {
        match &self.held {
            Some(f) => f.write_at(at as u64, &self.bytes[at..at + n]),
            None => Ok(()),
        }
    }
}

impl Disk {
    /// The most 62PC drives a System/38 takes (MCR Update's DASD rules).
    pub const DRIVES: usize = 6;
    /// The drives' OUs, drive 1 first: the OUs MCR Update accepts a 62PC on, in its order.
    pub const OUS: [u8; Self::DRIVES] = [0x11, 0x51, 0x91, 0xD1, 0x10, 0x50];

    /// The number (1-6) of the drive at `ou`, when `ou` is one of [`Self::OUS`].
    pub fn number(ou: u8) -> Option<usize> {
        Self::OUS.iter().position(|&o| o == ou).map(|i| i + 1)
    }

    /// The file of drive `n` in a machine's storage: `62PC1.img` to `62PC6.img`.
    pub fn file(n: usize) -> String {
        format!("62PC{n}.img")
    }

    /// The load source: drive 1's image.
    pub fn load_source(&self) -> Option<&DiskImage> {
        self.drives[0].as_ref()
    }

    /// Whether OU `ou` is this unit's: drives 1 and 2's always, drives 3-6's when they are
    /// declared, and drive 6's X'50' also when drive 5 is.  The DASD start-up sends a set-up
    /// (control 04, then 29s) to X'51' whether or not drive 2 is there, and the same to X'50'
    /// once drive 5 (X'10') is declared, whether or not drive 6 is: taken here to be the set-up of
    /// the two 62PC attachments, X'11', X'51', X'91' and X'D1' on one and X'10' and X'50' on the
    /// other, each through its X'5x' OU (the reading chosen here).
    pub fn has(&self, ou: u8) -> bool {
        match Self::number(ou) {
            Some(1 | 2) => true,
            Some(6) => self.drives[4].is_some() || self.drives[5].is_some(),
            Some(n) => self.drives[n - 1].is_some(),
            None => false,
        }
    }

    /// The image of the drive at `ou`.
    fn drive(&mut self, ou: u8) -> &mut Option<DiskImage> {
        &mut self.drives[Self::number(ou).expect("a 62PC OU") - 1]
    }

    fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        let cr: String = fob.command_response.iter().map(|b| format!("{b:02x}")).collect();
        let c = fob.command;
        let name = format!("storage/{}", Self::file(Self::number(fob.ou).expect("a 62PC OU")));
        if c & 0x04 != 0 && c & 0x03 == 0 {
            // a control command (SC21 p.7-18 bit 5, neither read nor write): taken, recorded;
            // its data address, when set, is not used
            self.commands.push((fob.ou, c, fob.command_response));
            if io.tracing() {
                io.trace(&format!("DISK OU {:02X}: control command {c:02X}, cmd/resp {cr}: taken (not interpreted)", fob.ou));
            }
            return Ok(Bstat::COMPLETE);
        }
        if c == 0x02 {
            // 02 read: B = the sector count (01 in every read seen; taken as a count), C-E = the
            // first sector's address ([`DiskImage::address`]), the data of each sector to the next
            // page of the ALE stack (or the one data page)
            let r = fob.command_response;
            let (mut cy, mut hd, mut se) = DiskImage::address(r[2], r[3], r[4]);
            let (c0, h0, s0) = (cy, hd, se);
            let count = usize::from(r[1].max(1));
            let pages = if fob.page_chaining() { Magazine::ale_stack(fob.address, count * 512, io)? } else { vec![fob.address] };
            for k in 0..count {
                let Some(&p) = pages.get(k) else {
                    return Err(ChannelStop(format!("DISK OU {:02X}: read of {count} sectors, the page chain ends after {k}", fob.ou)));
                };
                let sector = match &*self.drive(fob.ou) {
                    Some(img) => match DiskImage::offset(cy, hd, se) {
                        Some(o) => img.bytes[o..o + DiskImage::SECTOR_BYTES].to_vec(),
                        None => return Err(ChannelStop(format!("DISK OU {:02X}: read of cylinder {cy} head {hd} sector {se}: past the drive (cmd/resp {cr})", fob.ou))),
                    },
                    None => vec![0u8; DiskImage::SECTOR_BYTES],
                };
                io.write(p, &sector[DiskImage::DATA_AT..DiskImage::DATA_AT + (512 - p.page_offset() as usize).min(DiskImage::DATA)])?;
                // the sector's 8-byte header to the I/O RAR four above the data register (SM1
                // loads it with an AOB, A = 04, before every FOB to the drive): one 8-byte entry a
                // sector, the k-th at +8k -- storage management walks the list in 8-byte steps
                // (the reading chosen here)
                if let Some(h) = io.io_rar(4) {
                    io.write(h + 8 * k as u64, &sector[DiskImage::HEADER_AT..DiskImage::HEADER_AT + DiskImage::HEADER])?;
                }
                (cy, hd, se) = DiskImage::next(cy, hd, se);
            }
            if io.tracing() {
                io.trace(&format!("DISK OU {:02X}: read (02) cylinder {c0} head {h0} sector {s0} count {count}, cmd/resp {cr}: to {} (ALE {}){}", fob.ou, pages[0], pages.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(" "), if self.drive(fob.ou).is_none() { " (no image: zeros)" } else { "" }));
            }
            self.commands.push((fob.ou, c, fob.command_response));
            return Ok(Bstat::COMPLETE);
        }
        if c == 0x21 {
            // 21, the format write: B sectors from the address, along the track and then the
            // heads, each sector's header and data written zero (the emulator's reading), its ID
            // left as it is.  ASI formats a cylinder as B = FF from its first sector, advances
            // the address by B sectors and issues the remaining X'61' (255 + 97 = 352 = one
            // cylinder).
            let r = fob.command_response;
            let (c0, h0, s0) = DiskImage::address(r[2], r[3], r[4]);
            let count = usize::from(r[1]);
            let Some(img) = self.drive(fob.ou) else {
                return Err(ChannelStop(format!("DISK OU {:02X}: format of cylinder {c0} head {h0} sector {s0}: the drive has no image (declare {name})", fob.ou)));
            };
            if count == 0 {
                return Err(ChannelStop(format!("DISK OU {:02X}: format of cylinder {c0} head {h0} sector {s0} with count 0 (cmd/resp {cr}): not modelled", fob.ou)));
            }
            let (mut cy, mut hd, mut se) = (c0, h0, s0);
            for _ in 0..count {
                let Some(o) = DiskImage::offset(cy, hd, se) else {
                    return Err(ChannelStop(format!("DISK OU {:02X}: format of {count} sectors from cylinder {c0} head {h0} sector {s0}: past the drive (cmd/resp {cr})", fob.ou)));
                };
                img.bytes[o + DiskImage::HEADER_AT..o + DiskImage::SECTOR_BYTES].fill(0);
                (cy, hd, se) = DiskImage::next(cy, hd, se);
            }
            // the image is laid out in `next`'s order, so the sectors are one run of the file
            let first = DiskImage::offset(c0, h0, s0).expect("on the drive");
            img.persist(first, count * DiskImage::SECTOR_BYTES).map_err(|e| ChannelStop(format!("DISK OU {:02X}: the image: {e}", fob.ou)))?;
            if io.tracing() {
                io.trace(&format!("DISK OU {:02X}: format (21) cylinder {c0} head {h0} sector {s0} count {count}, cmd/resp {cr}: headers and data zero", fob.ou));
            }
            self.commands.push((fob.ou, c, fob.command_response));
            return Ok(Bstat::COMPLETE);
        }
        if c == 0x12 || c == 0x11 {
            // 12 read ID / 11 write ID: the 8-byte ID field of the addressed sector through the
            // I/O RAR four above the data register (ASI's request block +100, which the AOB before
            // the FOB loads there).  ASI's cylinder-358 scan reads every sector's ID and writes
            // back the ones it changes (the reading chosen here).
            let r = fob.command_response;
            let (cy, hd, se) = DiskImage::address(r[2], r[3], r[4]);
            let Some(o) = DiskImage::offset(cy, hd, se) else {
                return Err(ChannelStop(format!("DISK OU {:02X}: ID {c:02X} of cylinder {cy} head {hd} sector {se}: past the drive (cmd/resp {cr})", fob.ou)));
            };
            let Some(at) = io.io_rar(4) else {
                return Err(ChannelStop(format!("DISK OU {:02X}: ID {c:02X} with no ID register loaded (cmd/resp {cr})", fob.ou)));
            };
            let Some(img) = self.drive(fob.ou) else {
                return Err(ChannelStop(format!("DISK OU {:02X}: ID {c:02X}: the drive has no image (declare {name})", fob.ou)));
            };
            let id = if c == 0x12 {
                let id = img.id(o, cy, hd, se);
                io.write(at, &id)?;
                id
            } else {
                let id: [u8; 8] = io.read(at, 8)?.try_into().expect("8 bytes");
                img.bytes[o + DiskImage::ID_AT..o + DiskImage::ID_AT + DiskImage::ID].copy_from_slice(&id);
                img.persist(o, DiskImage::SECTOR_BYTES).map_err(|e| ChannelStop(format!("DISK OU {:02X}: the image: {e}", fob.ou)))?;
                id
            };
            if io.tracing() {
                io.trace(&format!(
                    "DISK OU {:02X}: {} ID cylinder {cy} head {hd} sector {se}, cmd/resp {cr}: {}",
                    fob.ou,
                    if c == 0x12 { "read (12)" } else { "write (11)" },
                    id.iter().map(|b| format!("{b:02x}")).collect::<String>()
                ));
            }
            self.commands.push((fob.ou, c, fob.command_response));
            return Ok(Bstat::COMPLETE);
        }
        if c == 0x22 {
            // 22 moves no data: with count B >= 1 after a write to the same sectors, taken as a
            // verify; with count 0 (start-up: cmd/resp 02 00 00 04 80 = cylinder 128 head 1), a
            // seek.  The address must exist; nothing moves (the reading chosen here)
            let r = fob.command_response;
            let (cy, hd, se) = DiskImage::address(r[2], r[3], r[4]);
            if DiskImage::offset(cy, hd, se).is_none() {
                return Err(ChannelStop(format!("DISK OU {:02X}: 22 to cylinder {cy} head {hd} sector {se}: past the drive (cmd/resp {cr})", fob.ou)));
            }
            if io.tracing() {
                let what = if r[1] == 0 { "seek".to_string() } else { format!("verify count {}", r[1]) };
                io.trace(&format!("DISK OU {:02X}: 22 ({what}) cylinder {cy} head {hd} sector {se}, cmd/resp {cr}: good", fob.ou));
            }
            self.commands.push((fob.ou, c, fob.command_response));
            return Ok(Bstat::COMPLETE);
        }
        if c == 0x01 {
            // 01 write: the mirror of 02 -- B the count, C-E the first sector; each sector's data
            // from the next page of the ALE stack, the first sector's 8-byte header from the
            // I/O RAR four above the data register (as the read)
            let r = fob.command_response;
            let (mut cy, mut hd, mut se) = DiskImage::address(r[2], r[3], r[4]);
            let (c0, h0, s0) = (cy, hd, se);
            let count = usize::from(r[1].max(1));
            let pages = if fob.page_chaining() { Magazine::ale_stack(fob.address, count * 512, io)? } else { vec![fob.address] };
            let Some(hl) = io.io_rar(4) else {
                return Err(ChannelStop(format!("DISK OU {:02X}: write with no header register loaded (cmd/resp {cr})", fob.ou)));
            };
            // one 8-byte header a sector, the k-th at +8k (as the read)
            let headers = io.read(hl, DiskImage::HEADER * count)?;
            let header = headers[..DiskImage::HEADER].to_vec();
            let Some(img) = self.drive(fob.ou) else {
                return Err(ChannelStop(format!("DISK OU {:02X}: write of cylinder {c0} head {h0} sector {s0}: the drive has no image (declare {name})", fob.ou)));
            };
            for k in 0..count {
                let Some(&p) = pages.get(k) else {
                    return Err(ChannelStop(format!("DISK OU {:02X}: write of {count} sectors, the page chain ends after {k}", fob.ou)));
                };
                let Some(o) = DiskImage::offset(cy, hd, se) else {
                    return Err(ChannelStop(format!("DISK OU {:02X}: write of cylinder {cy} head {hd} sector {se}: past the drive (cmd/resp {cr})", fob.ou)));
                };
                let data = io.read(p, DiskImage::DATA.min(512 - p.page_offset() as usize))?;
                img.bytes[o + DiskImage::HEADER_AT..o + DiskImage::HEADER_AT + DiskImage::HEADER].copy_from_slice(&headers[8 * k..8 * k + 8]);
                img.bytes[o + DiskImage::DATA_AT..o + DiskImage::DATA_AT + data.len()].copy_from_slice(&data);
                img.persist(o, DiskImage::SECTOR_BYTES).map_err(|e| ChannelStop(format!("DISK OU {:02X}: the image: {e}", fob.ou)))?;
                (cy, hd, se) = DiskImage::next(cy, hd, se);
            }
            if io.tracing() {
                io.trace(&format!(
                    "DISK OU {:02X}: write (01) cylinder {c0} head {h0} sector {s0} count {count}, cmd/resp {cr}: from {}, header {}",
                    fob.ou,
                    pages[0],
                    header.iter().map(|b| format!("{b:02x}")).collect::<String>()
                ));
            }
            self.commands.push((fob.ou, c, fob.command_response));
            return Ok(Bstat::COMPLETE);
        }
        if c == 0x0A {
            // 0A sense: 8 bytes to the I/O RAR four above the data register (SM1's DASD
            // start-up hands its sense buffer to the I/O routine for that register; the FOB's
            // own data address holds the command element).  A ready drive: byte 0 X'01' and byte
            // 2 X'82', the values SM1's first test takes straight to the drive set-up; byte 2
            // bit X'02' is taken as the ready bit it tests after a reset.  Bytes 1, 3-7 zero (a
            // stand-in).
            const READY: [u8; 8] = [0x01, 0x00, 0x82, 0, 0, 0, 0, 0];
            let to = io.io_rar(4).unwrap_or(fob.address);
            io.write(to, &READY)?;
            if io.tracing() {
                io.trace(&format!("DISK OU {:02X}: sense (0A), cmd/resp {cr}: 01 00 82 00.. (ready) to {to}", fob.ou));
            }
            self.commands.push((fob.ou, c, fob.command_response));
            return Ok(Bstat::COMPLETE);
        }
        if c == 0x29 {
            // 29: a parameter write as the 72MD's (SM1's first: cmd/resp 01 00.., data through
            // I/O RAR 5 = the FOB's data address); 16 bytes recorded, taken (no effect modelled)
            let data = io.read(fob.address, 16)?;
            if io.tracing() {
                io.trace(&format!("DISK OU {:02X}: command 29, cmd/resp {cr}, data {} {}: taken", fob.ou, fob.address, data.iter().map(|b| format!("{b:02x}")).collect::<String>()));
            }
            self.commands.push((fob.ou, c, fob.command_response));
            return Ok(Bstat::COMPLETE);
        }
        Err(ChannelStop(format!("DISK OU {:02X}: command {c:02X} (control {:02X}, data {}, cmd/resp {cr}): not modelled yet", fob.ou, fob.control, fob.address)))
    }
}

/// `n` bytes from the pages of a page chain, each from its address to the end of its 512-byte
/// page: [`scatter`]'s mirror.
pub(crate) fn gather(io: &mut dyn ChannelIo, pages: &[VirtualAddress], n: usize, what: &str) -> Result<Vec<u8>, ChannelStop> {
    let mut out = Vec::with_capacity(n);
    for &base in pages {
        if out.len() == n {
            break;
        }
        let room = (512 - base.page_offset() as usize).min(n - out.len());
        out.extend(io.read(base, room)?);
    }
    if out.len() < n {
        return Err(ChannelStop(format!("{what}: {n} bytes, the page chain ends after {}", out.len())));
    }
    Ok(out)
}

/// `data` into the pages of a page chain (an ALE stack's, or one data address), each from its
/// address to the end of its 512-byte page.
pub(crate) fn scatter(io: &mut dyn ChannelIo, pages: &[VirtualAddress], data: &[u8], what: &str) -> Result<(), ChannelStop> {
    let (mut done, mut k) = (0usize, 0usize);
    while done < data.len() {
        let Some(&base) = pages.get(k) else {
            return Err(ChannelStop(format!("{what}: {} bytes, the page chain ends after {done}", data.len())));
        };
        let room = (512 - base.page_offset() as usize).min(data.len() - done);
        io.write(base, &data[done..done + room])?;
        done += room;
        k += 1;
    }
    Ok(())
}

/// The 72MD diskette magazine drive SM1 names "MARINER (72MD)", OU X'12' (its init task's sixth
/// built-in OU descriptor).  Its commands are device dependent (SC21 p.7-18) and not
/// documented: each is modelled only as SM1 issues it and as far as SM1's code checks its
/// answer, every FOB's bytes traced.
#[derive(Clone, Debug, Default)]
pub struct Magazine {
    /// The set-up writes (command 29) taken: (command/response byte A, the data).
    pub setups: Vec<(u8, Vec<u8>)>,
    /// The control commands taken (command bit 5 on, no data): (command, command/response).
    pub controls: Vec<(u8, [u8; 6])>,
    /// The diskettes in the magazine, each in its position.
    pub diskettes: Vec<Diskette>,
    /// The diskette reads go to.
    pub selected: Selected,
    /// The reads made: (volume, cylinder, head, sector, bytes).
    pub reads: Vec<(String, u8, u8, u8, usize)>,
    /// The cylinder the access arm stands at: X'0C' and X'04' recalibrate it to 0, each command
    /// that positions moves it ([`Magazine::seek`]); `None` until the first of them (the arm is
    /// then taken to be where that command's ID says).
    pub cylinder: Option<u8>,
}

impl Magazine {
    /// The position command 74's byte A selects, from SM1's own table of the 23 positions:
    /// X'05'-X'0E' = positions 1-10, magazine 1's slots; X'12'-X'1B' = 11-20, magazine 2's (as
    /// the link loader numbers them); X'00'-X'02' = 21-23, the single slots.
    pub fn position(a: u8) -> Option<u8> {
        match a {
            0x05..=0x0E => Some(a - 4),
            0x12..=0x1B => Some(a - 7),
            0x00..=0x02 => Some(a + 21),
            _ => None,
        }
    }

    /// Command 74 bytes A that are not positions: SM1 sends X'2B', X'2E', X'2A' in turn, each
    /// waited on, for its request X'D3' and then clears its diskette state; the link loader
    /// sends X'2B' after its last diskette.  What each
    /// moves is not known: taken, and no diskette is left selected, so a read must select again.
    pub const MECHANISM: [u8; 3] = [0x2B, 0x2E, 0x2A];

    /// Command/response byte A of a command that positions (01, 02, 11, 19, 1A, 2C, 32), XOR
    /// X'7F': bit X'80' toward higher cylinders, the low 7 bits the distance, as SM1's driver
    /// builds it (#S1R00MD); the arm must arrive at byte C's cylinder.  Every FOB of a
    /// Service Library install and a CPF save to diskette does, so a seek that misses is the
    /// program's error or the model's: either way it stops the run, named.
    pub fn seek(&mut self, command_response: [u8; 6]) -> Result<(), ChannelStop> {
        let s = command_response[0] ^ 0x7F;
        let (up, distance, target) = (s & 0x80 != 0, i16::from(s & 0x7F), command_response[2] & 0x7F);
        let Some(at) = self.cylinder else {
            self.cylinder = Some(target);
            return Ok(());
        };
        let reached = if up { i16::from(at) + distance } else { i16::from(at) - distance };
        self.cylinder = Some(reached.clamp(0, 76) as u8);
        if reached != i16::from(target) {
            let cr: String = command_response.iter().map(|b| format!("{b:02x}")).collect();
            return Err(ChannelStop(format!(
                "72MD seek {}{distance} from cylinder {at} reaches {reached}, the command's ID names cylinder {target} (cmd/resp {cr})",
                if up { '+' } else { '-' }
            )));
        }
        Ok(())
    }

    /// The position the carriage bed stands at, its diskette in the drive station or just
    /// returned: the one the last command 74 selected, until a mechanism control (CPF's code
    /// begins each of its sequences with X'2A', SM1 ends its requests with X'2B', X'2E', X'2A').
    pub fn at_window(&self) -> Option<u8> {
        match self.selected {
            Selected::Position(p) => Some(p),
            Selected::Impl | Selected::None => None,
        }
    }

    /// The diskette in the drive station returned to its place in its magazine or its I/O slot,
    /// as the panel's Eject Diskette has the drive do (SC21-7735-03 p.1-18): the position it
    /// was returned to, `None` when the station held none.  No diskette is then selected; every
    /// diskette stays in the drive, where the operator can take it out.  The command the SCA
    /// sends the 72MD for this is not known: only what it leaves is modelled.
    pub fn return_diskette(&mut self) -> Option<u8> {
        let at = self.at_window();
        self.selected = Selected::None;
        at
    }

    /// The operator changes what `location` holds while the machine runs: its diskettes out,
    /// and `diskettes` in (none: the location left empty).  The Operator's Guide (SC21-7735-03
    /// ch.3) has the operator open the drive's cover, change the magazine or the diskette in
    /// its I/O slot, and close the cover; the system is not told, and finds the drive as it
    /// stands at its next operation.  The cover is opened and closed here in one step, between
    /// two of the system's commands: no command finds it open, and the next sense -- CPF's code
    /// begins each of its sequences with one -- reads the drive ready (byte 1 bit X'08' off), as
    /// every sense does (a choice: what the 72MD answers with its cover open is not known).  A
    /// magazine the carriage bed stands at is interlocked; the operator releases it by pressing
    /// the indicator and its retainer button together (p.3-3), which is what a change of it is
    /// taken to be, the carriage left where it stands: the next operation there finds the new
    /// diskette (CPF's code selects its position again at each sequence).  Returns the diskettes
    /// taken out.
    /// The files `files` (position, path) loaded at `location` ([`Diskette::open`]), what the
    /// place held taken out ([`Magazine::change`]).  A file the place held already is moved, not
    /// opened again (the drive holds its lock).  Refused, the drive unchanged, when a file does
    /// not open, or when a writable one is in another place of this drive already, or named
    /// twice: a diskette the system writes is in one place at a time.  Returns the diskettes
    /// taken out (not those moved).
    pub fn load(&mut self, location: Location, files: &[(u8, std::path::PathBuf)]) -> Result<Vec<Diskette>, String> {
        let mut leaving: Vec<Diskette> = self.diskettes.iter().filter(|d| location.holds(d.position)).cloned().collect();
        let mut new: Vec<Diskette> = Vec::new();
        for (position, path) in files {
            let canonical = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let here = |d: &&Diskette| d.canonical() == Some(canonical.as_path()) && !d.read_only();
            if let Some(d) = self.diskettes.iter().filter(|d| !location.holds(d.position)).chain(new.iter()).find(here) {
                return Err(format!("{}: already in {} of this drive, and a diskette the system writes is in one place at a time", path.display(), solstice_media::s38_diskette::place(d.position)));
            }
            let d = match leaving.iter().position(|d| d.canonical() == Some(canonical.as_path())) {
                Some(i) => {
                    let mut d = leaving.remove(i);
                    d.position = *position;
                    d
                }
                None => Diskette::open(*position, path)?,
            };
            new.push(d);
        }
        let moved: Vec<std::path::PathBuf> = new.iter().filter_map(|d| d.canonical().map(std::path::Path::to_path_buf)).collect();
        let mut out = self.change(location, new)?;
        out.retain(|d| d.canonical().map_or(true, |c| !moved.iter().any(|m| m == c)));
        Ok(out)
    }

    pub fn change(&mut self, location: Location, diskettes: Vec<Diskette>) -> Result<Vec<Diskette>, String> {
        if let Some(d) = diskettes.iter().find(|d| !location.holds(d.position)) {
            return Err(format!("position {} is not {location}'s (its positions are {})", d.position, location.positions_text()));
        }
        let (out, kept): (Vec<Diskette>, Vec<Diskette>) = std::mem::take(&mut self.diskettes).into_iter().partition(|d| location.holds(d.position));
        self.diskettes = kept;
        self.diskettes.extend(diskettes);
        self.diskettes.sort_by_key(|d| d.position);
        Ok(out)
    }
}

/// A place in the 72MD the operator loads: one of its two magazines of ten diskettes, one slot
/// of a magazine, or one of its three I/O slots, named as CPF's commands name them (LOC(*M1),
/// SC21-7735-03 p.13-6), a magazine's slot after a dot (`M2.3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    /// Magazine 1: positions 1-10.
    M1,
    /// Magazine 2: positions 11-20.
    M2,
    /// I/O slot 1, 2 or 3: position 21, 22 or 23.
    Slot(u8),
    /// One slot of a magazine, by its position 1-20: `M1.1`-`M1.10`, `M2.1`-`M2.10`.
    InMagazine(u8),
}

impl Location {
    pub const ALL: [Location; 5] = [Location::M1, Location::M2, Location::Slot(1), Location::Slot(2), Location::Slot(3)];

    /// The magazine positions it holds (the link loader's numbering, [`Magazine::position`]).
    pub fn positions(self) -> std::ops::RangeInclusive<u8> {
        match self {
            Location::M1 => 1..=10,
            Location::M2 => 11..=20,
            Location::Slot(n) => 20 + n..=20 + n,
            Location::InMagazine(p) => p..=p,
        }
    }

    pub fn holds(self, position: u8) -> bool {
        self.positions().contains(&position)
    }

    /// Where position `position` (1-23) is.
    pub fn of(position: u8) -> Option<Location> {
        Location::ALL.into_iter().find(|l| l.holds(position))
    }

    /// The one diskette's place that position `position` (1-23) is: `M1.3`, `M2.3`, `S1`.
    pub fn at(position: u8) -> Option<Location> {
        match position {
            1..=20 => Some(Location::InMagazine(position)),
            21..=23 => Some(Location::Slot(position - 20)),
            _ => None,
        }
    }

    /// Whether it is a magazine (else an I/O slot, which holds one diskette).
    pub fn magazine(self) -> bool {
        matches!(self, Location::M1 | Location::M2)
    }

    fn positions_text(self) -> String {
        let r = self.positions();
        if r.start() == r.end() {
            r.start().to_string()
        } else {
            format!("{}-{}", r.start(), r.end())
        }
    }
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Location::M1 => f.write_str("M1"),
            Location::M2 => f.write_str("M2"),
            Location::Slot(n) => write!(f, "S{n}"),
            Location::InMagazine(p) => write!(f, "M{}.{}", 1 + (p - 1) / 10, 1 + (p - 1) % 10),
        }
    }
}

impl std::str::FromStr for Location {
    type Err = String;

    /// `M1`, `M2`, `S1`, `S2` or `S3`, as CPF's LOC parameter spells them (with or without its
    /// `*`, in either case), or a magazine's slot, `M1.1`-`M1.10`, `M2.1`-`M2.10`.
    fn from_str(text: &str) -> Result<Location, String> {
        let t = text.trim().trim_start_matches('*').to_ascii_uppercase();
        let found = if t.contains('.') {
            let (m, n) = t.split_once('.').unwrap_or_default();
            let slot = n.parse::<u8>().ok().filter(|n| (1..=10).contains(n));
            [Location::M1, Location::M2].into_iter().find(|l| l.to_string() == m).zip(slot).map(|(l, n)| Location::InMagazine(l.positions().start() + n - 1))
        } else {
            Location::ALL.into_iter().find(|l| l.to_string() == t)
        };
        found.ok_or_else(|| format!("{text}: the diskette magazine drive's places are M1, M2 (the magazines), M1.1-M1.10 and M2.1-M2.10 (a magazine's slots) and S1, S2, S3 (the I/O slots)"))
    }
}

/// Which diskette the 72MD reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Selected {
    /// No command 74 yet: position 1, the IMPL diskette (SLV1A: PDG SC21-7876 p.1-143 code 190B).
    #[default]
    Impl,
    /// The position the last command 74 selected (1-23, [`Magazine::position`]).
    Position(u8),
    /// A mechanism control ([`Magazine::MECHANISM`]) came last: none until the next select.
    None,
}

/// A diskette: its raw image, a linear dump of its sectors in cylinder, head, sector order, and
/// its volume id (VOL1 label, cylinder 0 head 0 sector 7, bytes 4-9).  A diskette given by an
/// ImageDisk file ([`Diskette::open`]) is that file: the system's writes go to it.
#[derive(Clone, Debug)]
pub struct Diskette {
    /// The position it is declared in: 1-10 magazine 1's slots, 11-20 magazine 2's (the link
    /// loader's numbering; [`Magazine::position`]).
    pub position: u8,
    pub volume: String,
    pub bytes: Vec<u8>,
    /// The file it is; `None` (a diskette made in memory): writes stay in memory.
    pub file: Option<DisketteFile>,
}

/// The ImageDisk file a diskette is, and its records as written since it was read.
#[derive(Clone, Debug)]
pub struct DisketteFile {
    pub path: std::path::PathBuf,
    /// The file's own path, links and `..` resolved: what tells two names of one file apart.
    canonical: std::path::PathBuf,
    image: solstice_formats::imd::Image,
    /// The file held open for writing, its exclusive lock taken, while the diskette is in the
    /// drive; `None` when the file does not open for writing (read-only on the host).  Shared
    /// by the diskette's copies: the lock goes with the last of them.
    held: Option<std::sync::Arc<std::fs::File>>,
    /// A write grew a record: the file is to be written again whole ([`Diskette::flush`]).
    grown: bool,
}

impl Diskette {
    /// The image `bytes` in magazine position `position`, its volume id read from its VOL1 label.
    pub fn new(position: u8, bytes: Vec<u8>) -> Diskette {
        // the label's volume ID, none when what is there is not a label's text (a diskette never
        // initialized holds X'00' bytes): the rule `solstice_media::s38_diskette::volume` keeps
        let volume = bytes.get(6 * 128 + 4..6 * 128 + 10).map(cp037_decode).unwrap_or_default().trim().to_string();
        let volume = if volume.chars().all(|c| c.is_ascii_graphic() && c != '/' && c != '\\') { volume } else { String::new() };
        Diskette { position, volume, bytes, file: None }
    }

    /// The ImageDisk file at `path` in magazine position `position`: the diskette the file is.
    /// A file that opens for writing is held open with its exclusive lock taken, so another run
    /// cannot load it too (`solstice_host::fs::lock_exclusive`: the lock goes when the file is
    /// closed, or the process ends).  Refused when it is not an ImageDisk file, when another run
    /// holds it, or when it is writable and its directory takes no new file
    /// (`solstice_media::s38_diskette::access`).
    pub fn open(position: u8, path: &std::path::Path) -> Result<Diskette, String> {
        use solstice_formats::imd;
        use solstice_media::s38_diskette::{access, Access};
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !imd::is_imd(&bytes) {
            return Err(format!("{}: not an ImageDisk file (a diskette is given as its .imd file)", path.display()));
        }
        let image = imd::Image::parse(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        let canonical = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let held = match access(path)? {
            Access::ReadOnly => None,
            Access::Writable => {
                let f = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
                if !solstice_host::fs::lock_exclusive(&f) {
                    return Err(format!("{}: in use: another run has it in its drive (its lock is held)", path.display()));
                }
                Some(std::sync::Arc::new(f))
            }
        };
        let mut d = Diskette::new(position, image.raw());
        d.file = Some(DisketteFile { path: path.to_path_buf(), canonical, image, held, grown: false });
        Ok(d)
    }

    /// The file's own path (links and `..` resolved), when it is a file.
    pub fn canonical(&self) -> Option<&std::path::Path> {
        self.file.as_ref().map(|f| f.canonical.as_path())
    }

    /// The file it is, when it is one.
    pub fn path(&self) -> Option<&std::path::Path> {
        self.file.as_ref().map(|f| f.path.as_path())
    }

    /// Whether its file did not open for writing at the load (read-only on the host): the 72MD
    /// has no write protect, so a write to it stops the run.
    pub fn read_only(&self) -> bool {
        self.file.as_ref().is_some_and(|f| f.held.is_none())
    }

    /// Sectors per track and their size on `cyl`, `head`: a 512,512-byte image is 26 x 128 on
    /// every track (SLV1A, SLV1R); any other is IBM "2D": cylinder 0 head 0 26 x 128, cylinder 0
    /// head 1 26 x 256, cylinders 1-76 in one format, 15 x 512 (as IBM's diskettes are laid out)
    /// or, by the image's size, 26 x 256 or 8 x 1024 (GA21-9800-01 p.55's sector sizes;
    /// load/dump writes 1K sectors only, p.442).
    fn geometry(&self, cyl: u8, head: u8) -> (usize, usize) {
        if self.bytes.len() == 512_512 || (cyl == 0 && head == 0) {
            (26, 128)
        } else if cyl == 0 {
            (26, 256)
        } else {
            let data = self.bytes.len().saturating_sub(26 * 128 + 26 * 256);
            [(26, 256), (8, 1024)].into_iter().find(|(per, size)| data == 76 * 2 * per * size).unwrap_or((15, 512))
        }
    }

    /// The sector size of `cyl`, `head` as a command's N code (128 << N).
    fn size_code(&self, cyl: u8, head: u8) -> u8 {
        (self.geometry(cyl, head).1 / 128).trailing_zeros() as u8
    }

    /// The byte range of sector `sector` (1-based) of `cyl`, `head`, or `None` past the image.
    fn range(&self, cyl: u8, head: u8, sector: u8) -> Option<std::ops::Range<usize>> {
        let (per, size) = self.geometry(cyl, head);
        if sector == 0 || sector as usize > per || head > 1 {
            return None;
        }
        let mut off = 0usize;
        for c in 0..=cyl {
            for h in 0..2u8 {
                if c == cyl && h == head {
                    off += (sector as usize - 1) * size;
                    return (off + size <= self.bytes.len()).then_some(off..off + size);
                }
                let (p, s) = self.geometry(c, h);
                off += p * s;
            }
        }
        None
    }

    /// The bytes of sector `sector` (1-based) of `cyl`, `head`, or `None` past the image.
    pub fn sector(&self, cyl: u8, head: u8, sector: u8) -> Option<&[u8]> {
        self.range(cyl, head, sector).map(|r| &self.bytes[r])
    }

    /// The format byte (command/response byte E) a command must give to find the records of
    /// `cyl`, `head`: X'00' FM, 128-byte records (IBM's diskette 1 throughout, a 2D diskette's
    /// cylinder 0 head 0), X'80' + N MFM, 128 << N bytes, on the rest.
    fn track_format(&self, cyl: u8, head: u8) -> u8 {
        match self.size_code(cyl, head) {
            0 => 0x00,
            n => 0x80 | n,
        }
    }

    /// The sectors a transfer of `count` from `sector` of `cyl`, `head` covers: along the track,
    /// then on to head 1 of the same cylinder and no further (the drive does not move its arm
    /// within a command: the arm stands at one cylinder for each, [`Magazine::seek`]).  Each
    /// track must have the format `format` names; why not, if any is not so.
    fn extent(&self, cyl: u8, head: u8, sector: u8, count: usize, format: u8) -> Result<Vec<(u8, u8, u8)>, String> {
        let mut out = Vec::with_capacity(count);
        let (mut h, mut s) = (head, sector);
        while out.len() < count {
            if self.sector(cyl, h, s).is_none() {
                if s == 1 || h == 1 || out.is_empty() {
                    return Err(match out.is_empty() {
                        true => format!("cylinder {cyl} head {h} sector {s}: past the medium"),
                        false => format!("{count} sectors from cylinder {cyl} head {head} sector {sector} run off the cylinder after {}", out.len()),
                    });
                }
                (h, s) = (1, 1);
                continue;
            }
            if s == sector || s == 1 {
                let have = self.track_format(cyl, h);
                if have != format {
                    return Err(format!("format {format:02X} asked, cylinder {cyl} head {h} is {have:02X}"));
                }
            }
            out.push((cyl, h, s));
            s += 1;
        }
        Ok(out)
    }

    /// `data` written over sector `sector` of `cyl`, `head`, and into its file when it is one: in
    /// place, or (a record that grew) when [`Diskette::flush`] writes the file again; `false` past
    /// the image.  A file read-only on the host refuses it, the diskette unchanged.
    pub fn write(&mut self, cyl: u8, head: u8, sector: u8, data: &[u8]) -> std::io::Result<bool> {
        use solstice_formats::imd::Stored;
        use std::io::{Error, ErrorKind, Seek, SeekFrom, Write};
        let Some(r) = self.range(cyl, head, sector) else {
            return Ok(false);
        };
        let n = data.len().min(r.len());
        if self.read_only() {
            let p = self.path().map(|p| p.display().to_string()).unwrap_or_default();
            return Err(Error::new(ErrorKind::PermissionDenied, format!("{p} is read-only on the host (the drive has no write protect, so the write stops the run)")));
        }
        self.bytes[r.start..r.start + n].copy_from_slice(&data[..n]);
        if let Some(f) = self.file.as_mut() {
            let path = f.path.display().to_string();
            match f.image.write_sector(cyl, head, sector, &self.bytes[r]).map_err(|e| Error::new(ErrorKind::Other, format!("{path}: {e}")))? {
                Stored::InPlace { at, bytes } => {
                    let mut file: &std::fs::File = f.held.as_deref().expect("a writable diskette's file is held");
                    file.seek(SeekFrom::Start(at as u64))?;
                    file.write_all(&bytes)?;
                }
                Stored::Grown => f.grown = true,
            }
        }
        Ok(true)
    }

    /// The file written again whole when a write grew one of its records, in place, through the
    /// file the drive holds (its lock stays with it): the new version is first written to a
    /// copy beside it and synced, then over the file, which is synced and cut to its length, and
    /// the copy removed.  Should the host stop between, the copy is the whole new version.
    pub fn flush(&mut self) -> std::io::Result<()> {
        use std::io::{Seek, SeekFrom, Write};
        let Some(f) = self.file.as_mut().filter(|f| f.grown) else {
            return Ok(());
        };
        let bytes = f.image.encode();
        let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let copy = f.path.with_file_name(format!(".{name}.new{}", std::process::id()));
        {
            let mut c = std::fs::File::create(&copy)?;
            c.write_all(&bytes)?;
            c.sync_all()?;
        }
        let mut file: &std::fs::File = f.held.as_deref().expect("a writable diskette's file is held");
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&bytes)?;
        file.set_len(bytes.len() as u64)?;
        file.sync_all()?;
        std::fs::remove_file(&copy)?;
        f.grown = false;
        Ok(())
    }
}

impl Magazine {
    pub const OU: u8 = 0x12;
    /// Sense: 8 bytes (SM1 reserves 8 at its data address and tests byte 1 bit X'08').
    pub const SENSE: u8 = 0x0A;
    pub const READ_IOC: u8 = 0x2A;
    /// A write of 8 parameter bytes, sub-function in command/response byte A (SM1 sends X'40'
    /// then X'30').
    pub const SETUP: u8 = 0x29;
    /// Read (command 02: device-dependent 00000, read).
    pub const READ: u8 = 0x02;
    /// Write (command 01: device-dependent 00000, write).
    pub const WRITE: u8 = 0x01;
    /// Format a track (command 11; INZDKT).
    pub const FORMAT: u8 = 0x11;
    /// Write with the deleted-data mark (command 19; INZDKT's empty label slots, as their use
    /// suggests).
    pub const WRITE_DELETED: u8 = 0x19;
    /// Verify after a write (command 1A: a read that moves no data).
    pub const VERIFY: u8 = 0x1A;
    /// Read, device-dependent bits 00110: the VMC's AIPL issues it first (its load through the
    /// 72MD IOM) with the cmd/resp of a read: `7F EB 00 07 00 00` = 20 sectors from cylinder 0
    /// head 0 sector 7, 128-byte records -- the VOL1 label and the HDR1s after it.  Taken as
    /// command 02 (as that layout suggests); what bits 00110 add is not known.
    pub const READ_32: u8 = 0x32;
    /// Select a diskette (command 74, a control command; its slot in command/response byte A).
    pub const SELECT: u8 = 0x74;
    /// A seek (command 2C, a control command: CPF's SAVLIB and RSTLIB, byte A the seek and C
    /// the cylinder, no data).
    pub const SEEK: u8 = 0x2C;

    /// The page-chain addresses of an ALE stack at `at` that a transfer of `bytes` uses (SC21
    /// p.7-33: 8-byte ALEs, C3, control X'80' the last one, a 6-byte data address).  The device
    /// takes ALEs only until their pages hold the transfer, each from its address to the end of
    /// its 512-byte page: a stack need not mark its last entry, and the VMC reuses a stack's
    /// storage, so the entries past the transfer's are an earlier, longer transfer's or anything
    /// (CPF's SAVSYS to diskette: 18 ALEs for 9 1K sectors, then 6 stale ones, then none).
    pub(crate) fn ale_stack(at: VirtualAddress, bytes: usize, io: &mut dyn ChannelIo) -> Result<Vec<VirtualAddress>, ChannelStop> {
        let mut out = Vec::new();
        let mut held = 0usize;
        for k in 0..64u64 {
            if held >= bytes && !out.is_empty() {
                return Ok(out);
            }
            let ale = io.read(at + 8 * k, 8)?;
            if ale[0] != 0xC3 {
                return Err(ChannelStop(format!("72MD: the ALE at {} has type {:02X}, not C3 ({k} ALEs read, {held} of {bytes} bytes held)", at + 8 * k, ale[0])));
            }
            let page = VirtualAddress::new(ale[2..8].iter().fold(0u64, |a, b| a << 8 | *b as u64));
            held += 512 - page.page_offset() as usize;
            out.push(page);
            if ale[1] & 0x80 != 0 {
                return Ok(out);
            }
        }
        if held >= bytes {
            return Ok(out);
        }
        Err(ChannelStop(format!("72MD: the ALE stack at {at} holds {held} of the transfer's {bytes} bytes in 64 ALEs")))
    }

    fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        let cr: String = fob.command_response.iter().map(|b| format!("{b:02x}")).collect();
        match fob.command {
            Self::SENSE => {
                // ready: SM1 goes on when sense byte 1 bit X'08' is off and
                // aborts (SVL X'A0') when it is on; the other bytes are not read there
                io.write(fob.address, &[0; 8]).map_err(|e| ChannelStop(format!("72MD sense: {}", e.0)))?;
                if io.tracing() {
                    io.trace(&format!("72MD OU 12: sense (0A) -> 8 bytes 00 (ready: byte 1 bit X'08' off), cmd/resp {cr}"));
                }
                Ok(Bstat::COMPLETE)
            }
            Self::SETUP => {
                let data = io.read(fob.address, 8).map_err(|e| ChannelStop(format!("72MD 29: {}", e.0)))?;
                if io.tracing() {
                    io.trace(&format!("72MD OU 12: command 29, cmd/resp {cr}, data {} {}: taken", fob.address, data.iter().map(|b| format!("{b:02x}")).collect::<String>()));
                }
                self.setups.push((fob.command_response[0], data));
                Ok(Bstat::COMPLETE)
            }
            Self::READ | Self::READ_32 => {
                // cmd/resp: B = the sector count, complemented (FE one, EE seventeen against a
                // 17-page ALE stack); C = head X'80' + cylinder (C = 8F reads cylinder 15 head 1,
                // a module header; the DS4 directory gives places as CCC H SS); D = first sector
                // (1-based); E = X'80' + the record-size code (00 = 128, 82 = 512, 83 = 1024 for
                // load/dump, the N code); A the seek ([`Magazine::seek`]), F not yet read.  The
                // read runs on to head 1 of the cylinder, no further ([`Diskette::extent`]).
                let r = fob.command_response;
                let (cyl, head, sector, count) = (r[2] & 0x7F, r[2] >> 7, r[3], usize::from(!r[1]));
                self.seek(r)?;
                let position = match self.selected {
                    Selected::Impl => 1,
                    Selected::Position(p) => p,
                    Selected::None => return Err(ChannelStop(format!("72MD read (cmd/resp {cr}) after a mechanism control, with no position selected: not modelled"))),
                };
                let disk = self.diskettes.iter().find(|d| d.position == position);
                let Some(disk) = disk else {
                    return Err(ChannelStop(format!("72MD read: no diskette in position {position} of the magazine (what the 72MD answers for an empty position is not modelled: put one there before the system reads it, storage/diskettes/<position>-<VOL>.img at the boot or `media --diskette load` while it runs)")));
                };
                // a read with another format than the track's finds no record (taken: the drive
                // matches the ID's N and the recording): stop, the diskette is built wrong
                let sectors = disk.extent(cyl, head, sector, count, r[4]).map_err(|e| ChannelStop(format!("72MD read of {}: {e} (cmd/resp {cr})", disk.volume)))?;
                let data: Vec<u8> = sectors.iter().flat_map(|&(c, h, s)| disk.sector(c, h, s).unwrap_or_default().to_vec()).collect();
                let volume = disk.volume.clone();
                let pages = if fob.page_chaining() { Self::ale_stack(fob.address, data.len(), io)? } else { vec![fob.address] };
                scatter(io, &pages, &data, "72MD read")?;
                if io.tracing() {
                    io.trace(&format!(
                        "72MD OU 12: read ({:02X}) {volume} cyl {cyl} head {head} sector {sector} count {count}: {} bytes to {} (ALE pages {}), cmd/resp {cr}; first bytes {}",
                        fob.command,
                        data.len(),
                        pages[0],
                        pages.len(),
                        cp037_decode(&data[..data.len().min(16)])
                    ));
                }
                self.reads.push((volume, cyl, head, sector, data.len()));
                Ok(Bstat::COMPLETE)
            }
            Self::VERIFY => {
                // 1A after a write, the write's cmd/resp and no data address: a verify of the
                // sectors just written (a read-type command, SC21 p.7-18, that moves no data; as
                // the 62PC's 22).  The sectors must exist as the write found them; nothing moves
                // (the reading chosen here).
                let r = fob.command_response;
                let (cyl, head, sector, count) = (r[2] & 0x7F, r[2] >> 7, r[3], usize::from(!r[1]));
                self.seek(r)?;
                let Selected::Position(position) = self.selected else {
                    return Err(ChannelStop(format!("72MD verify (cmd/resp {cr}) with no position selected: not modelled")));
                };
                let Some(disk) = self.diskettes.iter().find(|d| d.position == position) else {
                    return Err(ChannelStop(format!("72MD verify: no diskette in position {position} of the magazine")));
                };
                disk.extent(cyl, head, sector, count, r[4]).map_err(|e| ChannelStop(format!("72MD verify of {}: {e} (cmd/resp {cr})", disk.volume)))?;
                if io.tracing() {
                    io.trace(&format!("72MD OU 12: verify (1A) {} cyl {cyl} head {head} sector {sector} count {count}: good, cmd/resp {cr}", disk.volume));
                }
                Ok(Bstat::COMPLETE)
            }
            Self::FORMAT => {
                // 11 format a track (INZDKT's first command after reading the label cylinder:
                // `7F E5 00 01 00 00` = 26 sectors from cylinder 0 head 0 sector 1, size code 0):
                // cmd/resp as the read (B the count complemented, C head X'80' + cylinder, D the
                // first sector, E X'80' + the size code).  The data are the sector IDs the track
                // is written with, 8 bytes a sector: C H R N, then 00000000 (INZDKT's, in order
                // 1..n); C and H must be the track's, N the size E gives, no R zero or twice.  The
                // image's track layout is fixed by its size, so a format must name the format the
                // track has; the sectors the IDs name are written zero (chosen here).
                let r = fob.command_response;
                let (cyl, head, sector, count) = (r[2] & 0x7F, r[2] >> 7, r[3], usize::from(!r[1]));
                self.seek(r)?;
                let Selected::Position(position) = self.selected else {
                    return Err(ChannelStop(format!("72MD format (cmd/resp {cr}) with no position selected: not modelled")));
                };
                let Some(disk) = self.diskettes.iter_mut().find(|d| d.position == position) else {
                    return Err(ChannelStop(format!("72MD format: no diskette in position {position} of the magazine")));
                };
                if r[4] != disk.track_format(cyl, head) {
                    return Err(ChannelStop(format!("72MD format of {} cylinder {cyl} head {head} with format {:02X}: the image's track is {:02X} (cmd/resp {cr}); the image is the wrong layout for this format", disk.volume, r[4], disk.track_format(cyl, head))));
                }
                if fob.control & 0x0C == 0 {
                    return Err(ChannelStop(format!("72MD format of {} cylinder {cyl} head {head} without its sector IDs (no data address; cmd/resp {cr})", disk.volume)));
                }
                let size = 128usize << disk.size_code(cyl, head);
                let pages = if fob.page_chaining() { Self::ale_stack(fob.address, 8 * count, io)? } else { vec![fob.address] };
                let data = gather(io, &pages, 8 * count, "72MD format")?;
                let ids: Vec<&[u8]> = data.chunks(8).map(|e| &e[..4]).collect();
                let wrong: Vec<String> = ids.iter().filter(|e| (e[0], e[1], e[3]) != (cyl, head, disk.size_code(cyl, head))).take(4).map(|e| e.iter().map(|b| format!("{b:02x}")).collect()).collect();
                if !wrong.is_empty() {
                    return Err(ChannelStop(format!("72MD format of {} cylinder {cyl} head {head} (format {:02X}) with sector IDs {} (cmd/resp {cr})", disk.volume, r[4], wrong.join(" "))));
                }
                let numbers: Vec<u8> = ids.iter().map(|e| e[2]).collect();
                if numbers.contains(&0) || (1..numbers.len()).any(|k| numbers[..k].contains(&numbers[k])) {
                    return Err(ChannelStop(format!("72MD format of {} cylinder {cyl} head {head}: sector numbers {numbers:?} (cmd/resp {cr})", disk.volume)));
                }
                // every sector the IDs name must be on the image's track before any is written:
                // a format that stops leaves the track as it was
                if let Some(s) = numbers.iter().find(|&&s| disk.sector(cyl, head, s).is_none()) {
                    return Err(ChannelStop(format!("72MD format of {} cylinder {cyl} head {head} sector {s}: past the medium (the image holds the track's sectors as its size lays them out; cmd/resp {cr})", disk.volume)));
                }
                for &s in &numbers {
                    disk.write(cyl, head, s, &vec![0u8; size]).map_err(|e| ChannelStop(format!("72MD format of {}: {e}", disk.volume)))?;
                }
                disk.flush().map_err(|e| ChannelStop(format!("72MD format of {}: {e}", disk.volume)))?;
                if io.tracing() {
                    io.trace(&format!("72MD OU 12: format (11) cyl {cyl} head {head} sector {sector} count {count} of {size} bytes, cmd/resp {cr}; data {} {}", fob.address, data.iter().map(|b| format!("{b:02x}")).collect::<String>()));
                }
                Ok(Bstat::COMPLETE)
            }
            Self::WRITE | Self::WRITE_DELETED => {
                // 19 (INZDKT, after VOL1: 19 sectors from cylinder 0 head 0 sector 8, the HDR1
                // slots) is taken as a write whose sectors carry the deleted-data address mark
                // (its low bits 01, a write, SC21 p.7-19); an image keeps the data and not the mark
                // 01 write, the read's mirror (cmd/resp as the read: B the sector count
                // complemented, C head X'80' + cylinder, D the first sector, E X'80' + the
                // record-size code): MCR Update copies its updated MCR to SLV1B with
                // `FE E2 01 01 82` = 29 512-byte sectors from cylinder 1 head 0 sector 1, the
                // MCR data set its read took 30 sectors of (the reading chosen here)
                let r = fob.command_response;
                let (cyl, head, sector, count) = (r[2] & 0x7F, r[2] >> 7, r[3], usize::from(!r[1]));
                self.seek(r)?;
                let Selected::Position(position) = self.selected else {
                    return Err(ChannelStop(format!("72MD write (cmd/resp {cr}) with no position selected: not modelled")));
                };
                let Some(disk) = self.diskettes.iter_mut().find(|d| d.position == position) else {
                    return Err(ChannelStop(format!("72MD write: no diskette in position {position} of the magazine")));
                };
                // the sectors the write covers, then their data in order through the page chain
                // (as scatter lays a read)
                let extent = disk.extent(cyl, head, sector, count, r[4]).map_err(|e| ChannelStop(format!("72MD write of {}: {e} (cmd/resp {cr})", disk.volume)))?;
                let sectors: Vec<(u8, u8, u8, usize)> = extent.into_iter().map(|(c, h, s)| (c, h, s, 128 << disk.size_code(c, h))).collect();
                let moved: usize = sectors.iter().map(|x| x.3).sum();
                let pages = if fob.page_chaining() { Self::ale_stack(fob.address, moved, io)? } else { vec![fob.address] };
                let data = gather(io, &pages, moved, "72MD write")?;
                let mut at = 0;
                for (c, h, s, size) in sectors {
                    disk.write(c, h, s, &data[at..at + size]).map_err(|e| ChannelStop(format!("72MD write to {}: {e}", disk.volume)))?;
                    at += size;
                }
                disk.flush().map_err(|e| ChannelStop(format!("72MD write to {}: {e}", disk.volume)))?;
                if io.tracing() {
                    let kept = if disk.file.is_some() { "to its file" } else { "in memory only" };
                    io.trace(&format!("72MD OU 12: write (01) {} cyl {cyl} head {head} sector {sector} count {count}: {moved} bytes from {} (ALE pages {}), {kept}, cmd/resp {cr}", disk.volume, pages[0], pages.len()));
                }
                Ok(Bstat::COMPLETE)
            }
            c if c & 0x04 != 0 && c & 0x03 == 0 => {
                // a control command (SC21 p.7-18: bit 5 control, neither read nor write): SM1's
                // first operation program sends 74 (cmd/resp 06..C0), 0C (2F..C0), 04 (00..C0)
                // with no data address; taken and kept, its meaning open, but for the arm: 0C and
                // 04 recalibrate it to cylinder 0, and CPF's 2C (SAVLIB, RSTLIB: byte A a seek,
                // C an ID, no data) moves it as a seek
                let a = fob.command_response[0];
                match c {
                    0x0C | 0x04 => self.cylinder = Some(0),
                    Self::SEEK => self.seek(fob.command_response)?,
                    _ => {}
                }
                if c == Self::SELECT {
                    if Self::MECHANISM.contains(&a) {
                        self.selected = Selected::None;
                    } else {
                        let Some(position) = Self::position(a) else {
                            return Err(ChannelStop(format!("72MD OU 12: select (74) byte A {a:02X} (cmd/resp {cr}): not a magazine position modelled")));
                        };
                        self.selected = Selected::Position(position);
                    }
                }
                if io.tracing() {
                    let what = match Self::position(a) {
                        _ if c == Self::SELECT && Self::MECHANISM.contains(&a) => "a mechanism control: no diskette selected".into(),
                        Some(p) if c == Self::SELECT => format!("select position {p}"),
                        _ => "not interpreted".into(),
                    };
                    io.trace(&format!("72MD OU 12: control command {c:02X}, cmd/resp {cr}: taken ({what})"));
                }
                self.controls.push((c, fob.command_response));
                Ok(Bstat::COMPLETE)
            }
            c => Err(ChannelStop(format!("72MD (OU 12) command {c:02X} (cmd/resp {cr}, data {}): not modelled yet", fob.address))),
        }
    }
}

/// The S/38 channel: the SCA on OU 01, the console on OU 02.  As the processor's `Bus` it has
/// no bus operation (the S/38 processor stops on `0D r,8`/`0D r,7` before asking).
#[derive(Default)]
pub struct S38Channel {
    /// OU 00, the channel itself ("CHANNEL", SM1's init task's first OU descriptor).
    pub unit0: ChannelUnit,
    pub sca: Sca,
    pub console: Console,
    pub magazine: Magazine,
    pub disk: Disk,
    /// OU 96, C0 and C1: the 9332 or 9335 subsystem, when declared.
    pub dfc: Option<crate::s38_9332::Dfc>,
    /// OU C0-CF: the 3370 actuators on the file processor attachment, when declared.
    pub nfp: Option<crate::s38_3370::Nfp>,
    /// OU 52, the 3430 tape unit.
    pub tape: crate::s38_tape::Tape3430,
    /// OU 15, the 3410 tape unit on its 3411 control.
    pub tape3410: crate::s38_3410::Tape3410,
    /// The work station controllers, each at a transmit OU and the receive OU above it.
    pub wsc: crate::s38_wsc::WorkStationControllers,
    /// The communications IOC's lines, each at a transmit OU and the receive OU eight above it.
    pub comm: crate::s38_comm::CommunicationsIoc,
    /// A unit behind the channel raised an attention: the machine owes the processor an I/O
    /// event (`SysImpi::channel_event`) so the held poll is asked again ([`S38Channel::take_wake`]).
    pub wake: bool,
    /// The FOBs the channel has run to units other than the SCA, and the count the panel's
    /// I/O light last saw ([`S38Channel::take_activity`]).
    pub operations: u64,
    pub operations_seen: u64,
}

impl S38Channel {
    /// Whether an attention was raised since the last look.
    pub fn take_wake(&mut self) -> bool {
        std::mem::take(&mut self.wake)
    }

    /// Whether the system asked the SCA for its power off since the last look.
    pub fn take_power_off(&mut self) -> bool {
        std::mem::take(&mut self.sca.power_off)
    }

    /// Whether the channel ran a FOB to a unit other than the SCA since the last look: what the
    /// panel's I/O light shows.
    pub fn take_activity(&mut self) -> bool {
        let moved = self.operations != self.operations_seen;
        self.operations_seen = self.operations;
        moved
    }
}

/// The operator/service panel's status and condition indicators (the Operator's Guide
/// SC21-7735-03 p.1-2..1-3; the Problem Determination Guide SC21-7876-6 p.1-6 and its light
/// charts p.1-20..1-33): Control Supply; the four check lights Power Check, Thermal Check, SCA
/// Check and Machine Check; Run, I/O and Manual; the sixteen condition indicators 0-15, whose
/// on/off pattern is a four-hex-digit code (the PDG's indicator codes).
///
/// What lights them here:
/// * Control Supply: on while the chassis runs ("usually on even when system power is off",
///   SC21-7735 p.1-3).
/// * Run: "on when the processor is executing" (p.1-3): a task is current; off in the wait
///   state (PDG p.1-32: "The Run light stays off longer than one minute": the system waits)
///   and while processing is stopped.
/// * I/O: "on when any input/output device other than the SCA is operating" (p.1-3): here,
///   the channel ran a FOB to a unit other than the SCA since the panel last looked.
/// * Manual: "on when processing has been stopped" (p.1-3): by CPU Stop (p.1-17), or at the
///   check stop.
/// * Machine Check: "a machine failure is detected that causes a machine termination"
///   (p.1-3): the check stop (SC21-9037-03 p.9-7: a Terminate Immediately in machine check
///   mode, or with no handler; "the SCA displays the state of the processor on the CE/Op
///   panel sequence indicators").
/// * The condition indicators: the Terminate Immediately's code at the check stop
///   (SC21-9037-03 p.7-78's "Operator panel light-emitting diode readout = hex 0832", a PDG
///   indicator code), light 0 its high-order bit (IBM's bit numbering, a choice); zero until
///   then.  The patterns the SCA shows during the IMPL (p.1-2: "these 16 lights flicker on and
///   off") are not modelled.
/// * Power Check, Thermal Check, SCA Check: never; nothing here fails that way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lights {
    pub control_supply: bool,
    pub power_check: bool,
    pub thermal_check: bool,
    pub sca_check: bool,
    pub machine_check: bool,
    /// The condition indicators as their code, light 0 its high-order bit.
    pub indicator: u16,
    pub run: bool,
    pub io: bool,
    pub manual: bool,
}

impl Lights {
    /// Condition indicator `n` (0-15).
    pub fn numbered(self, n: usize) -> bool {
        n < 16 && (self.indicator >> (15 - n)) & 1 != 0
    }

    /// The lights of the processor `cpu` as it stands: `stop` the halt it stopped at (a check
    /// stop lights Machine Check and Manual, and a Terminate Immediately's code the numbered
    /// lights), `cpu_stopped` whether the panel holds it (CPU Stop, or the reset Eject Diskette
    /// leaves it in).  The channel's activity is taken
    /// ([`S38Channel::take_activity`]).
    pub fn of<A: solstice_cpu_impi::system::observe::Observer>(cpu: &mut S38Processor<A>, stop: Option<&solstice_cpu_impi::system::Halt>, cpu_stopped: bool) -> Lights {
        let check = stop.and_then(check_stop);
        let io = cpu.bus_mut().is_some_and(S38Channel::take_activity);
        // Not modelled: the patterns the SCA's own microcode puts on the condition indicators
        // during the IMPL (SC21-7735-03 p.1-2; the PDG's long-running codes, 3F05 and the
        // rest).  They would come in here, as a pattern the SCA model keeps (a field of `Sca`,
        // set where its overlays run: commands 21 and 34) shown while no check stop stands.
        Lights {
            control_supply: true,
            machine_check: check.is_some(),
            indicator: check.flatten().unwrap_or(0),
            run: stop.is_none() && !cpu_stopped && cpu.cpu.cur.is_some(),
            io,
            manual: cpu_stopped || check.is_some(),
            ..Lights::default()
        }
    }
}

/// Whether the processor's halt `h` is the check stop, and with what code: a Terminate
/// Immediately's (SC21-9037-03 p.9-7, "Check Stop Initiated by IMP"), or none for a machine
/// check the processor stopped on.  `None`: the emulator's own stop (a path not modelled, the
/// operator's, a bus the model could not answer), not the machine's.
pub fn check_stop(h: &solstice_cpu_impi::system::Halt) -> Option<Option<u16>> {
    use solstice_cpu_impi::system::Halt;
    match h {
        Halt::Terminate { code, .. } => Some(Some(*code)),
        Halt::Check(why) if !why.starts_with("BUS: ") => Some(None),
        _ => None,
    }
}

impl Channel for S38Channel {
    fn fob(&mut self, fob: &Fob, io: &mut dyn ChannelIo) -> Result<FobEnd, ChannelStop> {
        let data = FobData::of(fob, io)?;
        if fob.ou() != SCA_OU {
            self.operations += 1;
        }
        match fob.ou() {
            ChannelUnit::OU => self.unit0.fob(&data, io),
            SCA_OU => {
                let r = self.sca.fob(&data, io).map(FobEnd::Complete);
                if std::mem::take(&mut self.sca.attention) {
                    // X'80': the status the VMC's SCA IOM's attention handler turns into the
                    // request's X'80'.  With F = 02 alone the VMC takes the power-on as failed
                    // and logs it; X'82': taken as "the call succeeded" (a stand-in)
                    self.unit0.attentions.push_back((SCA_OU, 0x82));
                    self.wake = true;
                }
                r
            }
            Magazine::OU => self.magazine.fob(&data, io).map(FobEnd::Complete),
            ou if self.disk.has(ou) => self.disk.fob(&data, io).map(FobEnd::Complete),
            crate::s38_tape::Tape3430::OU => {
                let r = self.tape.fob(&data, io).map(FobEnd::Complete);
                if let Some(f) = self.tape.attention.take() {
                    self.unit0.attentions.push_back((crate::s38_tape::Tape3430::OU, f));
                    self.wake = true;
                }
                r
            }
            crate::s38_3410::Tape3410::OU => {
                let r = self.tape3410.fob(&data, io).map(FobEnd::Complete);
                if let Some(f) = self.tape3410.attention.take() {
                    self.unit0.attentions.push_back((crate::s38_3410::Tape3410::OU, f));
                    self.wake = true;
                }
                r
            }
            // OU 03, the console's partner port: SM1 sends it the Cancel (4C) of a pending
            // read
            CONSOLE_OU | CONSOLE_PARTNER_OU if data.page_chaining() => Err(ChannelStop(format!("console OU {:02X} FOB at {}: page chaining (an ALE stack) is not modelled for the console", data.ou, data.at))),
            CONSOLE_OU | CONSOLE_PARTNER_OU => self.console.screen.fob(&data, io),
            ou if self.wsc.has(ou) => self.wsc.fob(&data, io),
            ou if self.comm.has(ou) => self.comm.fob(&data, io),
            ou if self.dfc.as_ref().is_some_and(|d| d.has(ou)) => self.dfc.as_mut().expect("declared").fob(&data, io).map(FobEnd::Complete),
            ou if self.nfp.as_ref().is_some_and(|n| n.has(ou)) => self.nfp.as_mut().expect("declared").fob(&data, io).map(FobEnd::Complete),
            ou => Err(ChannelStop(format!("FOB to OU {ou:02X}: no unit there (the S/38 machine has the SCA on 01 and the console on 02 and 03)"))),
        }
    }
    fn takes(&self, fob: &Fob) -> bool {
        match fob.ou() {
            crate::s38_tape::Tape3430::OU => self.tape.takes(fob.command()),
            crate::s38_3410::Tape3410::OU => self.tape3410.takes(fob.command()),
            _ => true,
        }
    }
    fn take_event(&mut self) -> bool {
        let screen = self.console.screen.take_event();
        self.take_wake() | screen | self.comm.take_event()
    }

    fn poll(&mut self, fob: &Fob, io: &mut dyn ChannelIo) -> Result<Option<Bstat>, ChannelStop> {
        let data = FobData::of(fob, io)?;
        match fob.ou() {
            CONSOLE_OU | CONSOLE_PARTNER_OU => self.console.screen.poll(&data, io),
            ChannelUnit::OU => self.unit0.attention(&data, io),
            ou if self.wsc.has(ou) => self.wsc.poll(&data, io),
            ou if self.comm.has(ou) => self.comm.poll(&data, io),
            ou => Err(ChannelStop(format!("OU {ou:02X}: no FOB of this unit is pending"))),
        }
    }
}

impl Bus for S38Channel {
    fn operate(&mut self, op: &BusOp, _io: &mut dyn BusIo) -> Result<Completion, BusFault> {
        Err(BusFault::Stop(format!("BUS: a bus operation at {} on the S/38 machine, which has no bus", op.va)))
    }
    fn channel(&mut self) -> Option<&mut dyn Channel> {
        Some(self)
    }
}

/// The IMPI processor run as a System/38 over the S/38 channel (`A`: the observers a system adds).
pub type S38Processor<A = ()> = solstice_cpu_impi::system::SysImpi<S38Channel, crate::Observers<A>>;
/// The System/38 machine: the machine's laps, scheduler and idle service over that processor.
pub type S38Machine<A = ()> = solstice_machine::Machine<S38Processor<A>, crate::ImpiModel>;

/// The System/38's processor layout: no HLIC table (the AS/400 hash table is given an empty
/// place and is never read), and frame words that are real addresses at any main store.
const NO_HLIC: solstice_cpu_impi::system::HlicLayout = solstice_cpu_impi::system::HlicLayout {
    hash_table: solstice_cpu_impi::address::RealAddress::new(0),
    hash_entries: 1,
    spare_messages: solstice_cpu_impi::address::RealAddress::new(0),
    frame_word_shift: 0,
};

/// The processor of a System/38 over `image` placed at real 0 of a main store of `main_store`
/// bytes (the rest zero), `Arch::S38`, the channel `channel`, observed by `observers`; started:
/// the first TDE of the prime TDQ the image's CAT names at +0x52 is dispatched, as the HMC's
/// hand-over does after an IMPL (SC21-9037-03 p.9-2).  Nothing else is written: no AS/400
/// hand-over value, no HLIC table (an S/38 has none; the processor's AS/400 hash table is
/// given an empty place and is never read on the S/38).
pub fn processor<A: solstice_cpu_impi::system::observe::Observer>(image: &[u8], main_store: u64, channel: S38Channel, observers: crate::Observers<A>) -> Result<S38Processor<A>, solstice_cpu_impi::system::Halt> {
    use solstice_cpu_impi::address::Arch;
    use solstice_cpu_impi::system::{Halt, SysImpi};
    if image.len() as u64 > main_store {
        return Err(Halt::Check(format!("the S/38 image is {} bytes, over the main store's {main_store}", image.len())));
    }
    let mut store = vec![0u8; main_store as usize];
    store[..image.len()].copy_from_slice(image);
    let mut cpu = SysImpi::from_image_observed(store, NO_HLIC, channel, observers);
    cpu.set_arch(Arch::S38);
    cpu.start()?;
    Ok(cpu)
}

/// The processor of a System/38 for a resume: a main store of `main_store` bytes, all zero,
/// `Arch::S38`, the channel `channel`, observed by `observers`; not started -- the snapshot's
/// state is read over it (`crate::snapshot::load`, [`SysImpi::restore_s38`]).
///
/// [`SysImpi::restore_s38`]: solstice_cpu_impi::system::SysImpi::restore_s38
pub fn processor_to_resume<A: solstice_cpu_impi::system::observe::Observer>(main_store: u64, channel: S38Channel, observers: crate::Observers<A>) -> S38Processor<A> {
    use solstice_cpu_impi::address::Arch;
    use solstice_cpu_impi::system::SysImpi;
    let mut cpu = SysImpi::from_image_observed(vec![0u8; main_store as usize], NO_HLIC, channel, observers);
    cpu.set_arch(Arch::S38);
    cpu
}

/// A hand-assembled S/38 image for the smoke test and a first `boot`: a CAT at 0 (prime TDQ
/// 0000 0100 0358), one IOM task (IMP, TDE 8E00, code at 9000) and two OU tasks (HMC
/// procedures waiting on their OUQs: the SCA's, TDE 8C00 on OUQ 0440, key 0000 0001; the
/// console's, TDE 8D00 on OUQ 0400, key 0000 0002; both answer to the IOMQ at 0420).  The IOM:
///
/// ```text
/// 9000  68 40 5000          SENDM B4,0,0(B5)          ORE A000 (FOB C6 to OU 01, command 12: the rotary switches into B100) -> SCA OUQ
/// 9004  D9 6E 7000 8000     RECM  B6,E,0(B7),0(B8)    the response from the IOMQ
/// 900A  68 90 A000          SENDM B9,0,0(BA)          ORE A100 (FOB C6 to OU 02, command 01: 5 bytes, 'HELLO') -> console OUQ
/// 900E  D9 6E 7000 8000     RECM  B6,E,0(B7),0(B8)
/// 9014  0D C4               TI    R(C)                 the end, R(C) = X'5338' (no machine check handler: the check
///                                                      stop, its code on the panel's numbered lights)
/// ```
pub fn smoke_image() -> Vec<u8> {
    let mut m = vec![0u8; 0xB200];
    let mut put = |at: usize, h: &str| {
        let s: String = h.chars().filter(|c| !c.is_whitespace()).collect();
        for (k, i) in (0..s.len()).step_by(2).enumerate() {
            m[at + k] = u8::from_str_radix(&s[i..i + 2], 16).expect("hex");
        }
    };
    let reg = |t: usize, n: usize| t + 0x32 + 6 * n;
    // the CAT: the prime TDQ (+52); the rest of the CAT zero (no SVL table, ACQ, timers or
    // machine check handler: the toy needs none)
    put(0x52, "0000 0100 0358");
    put(0x358, "1000 0000 0100 8E00");
    // the IOM task
    put(0x8E00, "2500");
    put(0x8E08, "0000 03E8");
    put(0x8E14, "F780 0000 0100 0358");
    put(0x8E2C, "0000 0000 9000");
    put(reg(0x8E00, 0), "0000 0100 9000");
    put(reg(0x8E00, 4), "0000 0100 A000");
    put(reg(0x8E00, 5), "0000 0100 0440");
    put(reg(0x8E00, 7), "0000 0100 0420");
    put(reg(0x8E00, 8), "0000 0100 0460");
    put(reg(0x8E00, 9), "0000 0100 A100");
    put(reg(0x8E00, 0xA), "0000 0100 0400");
    put(reg(0x8E00, 0xC), "0000 0000 5338");
    put(0x9000, "6840 5000  D96E 7000 8000  6890 A000  D96E 7000 8000  0DC4");
    // the OU tasks: HMC procedures (status bit 1), R(9) = D0 B8 (search: key equal)
    for (t, ouq, key) in [(0x8C00, "0000 0100 0440", "0000 0100 0450"), (0x8D00, "0000 0100 0400", "0000 0100 0454")] {
        put(t, "2500");
        put(t + 8, "0000 03E0");
        put(t + 0x16, ouq);
        put(t + 0x2C, "4000 0000 0000");
        put(reg(t, 9), "0000 0000 D0B8");
        put(reg(t, 0xA), "0000 0100 0420");
        put(reg(t, 0xE), ouq);
        put(reg(t, 0xF), key);
    }
    // the queues: the console's OUQ (0400, its OU task waiting), the IOMQ (0420), the SCA's
    // OUQ (0440, its OU task waiting); key length 4; the search keys at 0450 / 0454
    put(0x400, "1000 0000 0100 8D00 0003");
    put(0x420, "0000 0000 0000 0000 0003");
    put(0x440, "1000 0000 0100 8C00 0003");
    put(0x450, "0000 0001 0000 0002");
    // the OREs: SRM type 011, key, BSTAT 0, one FOB (end of program, set data address)
    put(0xA000, "6000 0000 0000 0000 0000 0001 0000 0000");
    put(0xA010, "C688 0000 0100 B100 0112 0000 0000 0000");
    put(0xA100, "6000 0000 0000 0000 0000 0002 0000 0000");
    put(0xA110, "C688 0000 0100 B000 0201 0000 0000 0005");
    // the data: 'HELLO' in EBCDIC; B100 takes the switches
    put(0xB000, "C8C5 D3D3 D6");
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_impi::address::Step;
    use solstice_cpu_impi::system::Halt;
    use std::sync::{Arc, Mutex};

    /// A command log keeps the last [`CommandLog::KEPT`] commands, oldest first, and counts
    /// them all.
    #[test]
    fn a_command_log_keeps_the_last_commands() {
        let mut log = CommandLog::default();
        for i in 0..1000u32 {
            log.push(i);
        }
        assert_eq!(log.len(), CommandLog::<u32>::KEPT);
        assert_eq!(log.taken(), 1000);
        assert_eq!(log.iter().next(), Some(&(1000 - CommandLog::<u32>::KEPT as u32)));
        assert_eq!(log.last(), Some(&999));
        let mut short = CommandLog::default();
        short.push(1u8);
        short.push(2);
        assert_eq!(short, [1, 2]);
    }

    #[test]
    fn the_frame_words_of_a_system_38_are_real_addresses_at_any_main_store() {
        for mb in [2u64, 16, 32] {
            let cpu = processor(&smoke_image(), mb << 20, S38Channel::default(), crate::observers(())).unwrap();
            assert_eq!(cpu.cpu.frame_word_shift(), 0, "{mb} MB");
            assert_eq!(processor_to_resume(mb << 20, S38Channel::default(), crate::observers(())).cpu.frame_word_shift(), 0, "{mb} MB, to resume");
        }
    }

    /// The panel's lights as the processor stands: running a task (Run, I/O after a FOB),
    /// stopped by CPU Stop (Manual), at the check stop of a Terminate Immediately (Machine
    /// Check, Manual, the code on the numbered lights, light 0 its high-order bit).
    #[test]
    fn the_lights_follow_the_processor_and_a_terminate_immediately_shows_its_code() {
        let mut cpu = processor(&smoke_image(), 2 << 20, S38Channel::default(), crate::observers(())).unwrap();
        let at_start = Lights::of(&mut cpu, None, false);
        assert!(at_start.control_supply && at_start.run && !at_start.io && !at_start.manual && !at_start.machine_check, "{at_start:?}");
        let end = cpu.run_to(1_000).unwrap_err();
        assert!(Lights::of(&mut cpu, None, true).manual, "CPU Stop: Manual");
        assert!(!Lights::of(&mut cpu, None, true).run, "and Run off");
        let stopped = Lights::of(&mut cpu, Some(&Halt::Terminate { reg: 1, code: 0x0821 }), false);
        assert_eq!((stopped.machine_check, stopped.manual, stopped.run, stopped.indicator), (true, true, false, 0x0821));
        let lit: Vec<usize> = (0..16).filter(|n| stopped.numbered(*n)).collect();
        assert_eq!(lit, [4, 10, 15], "0821: lights 4, 10 and 15");
        assert!(Lights::of(&mut cpu, Some(&end), false).machine_check, "the smoke image's own TI: {end:?}");
        assert!(check_stop(&Halt::Check("BUS: no answer".into())).is_none(), "the bus model's stop is the emulator's");
        assert_eq!(check_stop(&Halt::WaitForever), None);
    }

    /// Eject Diskette, the machine's part: main storage cleared, and the diskette in the drive
    /// station returned to its place, whichever of the 23 it came from; every diskette stays in
    /// the drive.
    #[test]
    fn eject_diskette_clears_main_storage_and_empties_the_drive_station() {
        use solstice_cpu_impi::system::BusIo;
        let mut cpu = processor(&smoke_image(), 2 << 20, S38Channel::default(), crate::observers(())).unwrap();
        assert!(cpu.real().iter().any(|b| *b != 0), "the image is in main storage");
        cpu.clear_main_storage();
        assert!(cpu.real().iter().all(|b| *b == 0), "cleared");
        let diskette = |position| Diskette { position, volume: format!("V{position}"), bytes: Vec::new(), file: None };
        let mut drive = Magazine { diskettes: vec![diskette(3), diskette(13), diskette(21)], ..Magazine::default() };
        // nothing selected since the IMPL: the station holds none
        assert_eq!((drive.return_diskette(), drive.selected), (None, Selected::None));
        // one of a magazine's, and one from an I/O slot: back to where it came from
        for (position, place) in [(13, "M2.3"), (21, "S1")] {
            drive.selected = Selected::Position(position);
            assert_eq!(drive.at_window(), Some(position));
            let returned = drive.return_diskette();
            assert_eq!(returned.and_then(Location::at).map(|l| l.to_string()).as_deref(), Some(place));
            assert_eq!((drive.selected, drive.at_window()), (Selected::None, None));
        }
        assert_eq!(drive.return_diskette(), None, "returned already");
        assert_eq!(drive.diskettes.len(), 3, "nothing left the drive");
    }

    /// The smoke test: the hand-assembled image runs on the S/38 machine; the SCA reads the
    /// rotary switches, the console's screen receives the FOB, each ORE comes back to the IOM
    /// with BSTAT command complete, and the IOM ends with a Terminate Immediately whose code
    /// the panel's numbered lights show.
    #[test]
    fn the_smoke_image_writes_hello_to_the_console_and_ends_with_a_code_on_the_panel() {
        let got: Arc<Mutex<Vec<FobData>>> = Arc::default();
        let seen = got.clone();
        let channel = S38Channel {
            console: Console {
                screen: Box::new(CallbackScreen(move |f: &FobData| {
                    seen.lock().unwrap().push(f.clone());
                    Bstat::COMPLETE
                })),
            },
            sca: Sca { switches: [0x54, 0x02], ..Default::default() },
            ..Default::default()
        };
        let mut cpu = processor(&smoke_image(), 2 << 20, channel, crate::observers(())).unwrap();
        cpu.trace_on(Box::new(()));
        let end = cpu.run_to(1_000);
        assert!(matches!(end, Err(Halt::Terminate { reg: 0xC, code: 0x5338 })), "the IOM ends at its TI: {end:?}");
        let lights = Lights::of(&mut cpu, end.as_ref().err(), false);
        assert_eq!((lights.indicator, lights.machine_check, lights.manual, lights.run, lights.io), (0x5338, true, true, false, true));
        assert_eq!(cpu.cpu.mem.u16(solstice_cpu_impi::address::RealAddress::new(0xB100)), 0x5402, "the SCA read the switches");
        let fobs = got.lock().unwrap().clone();
        assert_eq!(fobs.len(), 1, "the console got one FOB");
        let f = &fobs[0];
        assert_eq!((f.ou, f.command, f.address.bits()), (0x02, 0x01, 0x0000_0100_B000));
        assert_eq!(f.bytes, [0xC8, 0xC5, 0xD3, 0xD3, 0xD6]);
        assert_eq!(f.text(), "c8c5d3d3d6 'HELLO'");
        for ore in [0xA000u32, 0xA100] {
            let at = solstice_cpu_impi::address::RealAddress::new(ore + 0xE);
            assert_eq!(cpu.cpu.mem.u16(at), 0x0100, "ORE {ore:X}: BSTAT command complete");
        }
        assert_eq!(cpu.cpu.b[6], 0x0000_0100_A100, "the IOM received the console's ORE last");
        let trace = cpu.take_trace_lines().join("\n");
        assert!(trace.contains("OU task 008D00 receives ORE 00A100"), "{trace}");
    }

    /// A work station controller under the processor's own OU tasks: an IOM (TDE 8E00) sends the
    /// transmit OU (30, its OU task 8C00 on OUQ 0440) the vary-on's load (14) and a write (11) to
    /// unit 5, then the receive OU (31, OU task 8D00 on OUQ 0400, QCT 0500) a read (12), and ends
    /// with TI R(C) once the read is back:
    ///
    /// ```text
    /// 9000  68 40 5000          SENDM B4 (ORE A000: load) -> 0440    9004  RECM from the IOMQ
    /// 900A  68 90 A000          SENDM B9 (ORE A100: write) -> 0440   900E  RECM
    /// 9014  68 B0 D000          SENDM BB (ORE A200: read) -> 0400    9018  RECM
    /// 901E  0D C4               TI    R(C)
    /// ```
    ///
    /// The load answers X'28' in its ORE; the write reaches the station; the read takes the record
    /// the station keyed (queued before the run: a read that pends is the unit tests').
    #[test]
    fn a_work_station_controller_runs_under_the_ou_tasks() {
        use solstice_cpu_impi::address::RealAddress;
        let mut m = vec![0u8; 0xB300];
        let mut put = |at: usize, h: &str| {
            let s: String = h.chars().filter(|c| !c.is_whitespace()).collect();
            for (k, i) in (0..s.len()).step_by(2).enumerate() {
                m[at + k] = u8::from_str_radix(&s[i..i + 2], 16).expect("hex");
            }
        };
        let reg = |t: usize, n: usize| t + 0x32 + 6 * n;
        put(0x52, "0000 0100 0358");
        put(0x358, "1000 0000 0100 8E00");
        put(0x8E00, "2500");
        put(0x8E08, "0000 03E8");
        put(0x8E14, "F780 0000 0100 0358");
        put(0x8E2C, "0000 0000 9000");
        for (n, v) in [(0, "9000"), (4, "A000"), (5, "0440"), (7, "0420"), (8, "0460"), (9, "A100"), (0xA, "0440"), (0xB, "A200"), (0xD, "0400")] {
            put(reg(0x8E00, n), &format!("0000 0100 {v}"));
        }
        put(reg(0x8E00, 0xC), "0000 0000 5338");
        put(0x9000, "6840 5000  D96E 7000 8000  6890 A000  D96E 7000 8000  68B0 D000  D96E 7000 8000  0DC4");
        for (t, ouq, key) in [(0x8C00, "0000 0100 0440", "0000 0100 0450"), (0x8D00, "0000 0100 0400", "0000 0100 0454")] {
            put(t, "2500");
            put(t + 8, "0000 03E0");
            put(t + 0x16, ouq);
            put(t + 0x2C, "4000 0000 0000");
            put(reg(t, 9), "0000 0000 D0B8");
            put(reg(t, 0xA), "0000 0100 0420");
            put(reg(t, 0xE), ouq);
            put(reg(t, 0xF), key);
        }
        put(reg(0x8D00, 0xD), "0000 0100 0500");
        put(0x510, "8000 0000 0000 0000 0000 0001");
        put(0x400, "1000 0000 0100 8D00 0003");
        put(0x420, "0000 0000 0000 0000 0003");
        put(0x440, "1000 0000 0100 8C00 0003");
        put(0x450, "0000 0001 0000 0002");
        put(0xA000, "6000 0000 0000 0000 0000 0001 0000 0000");
        put(0xA010, "C688 0000 0100 B100 3014 0301 0000 0000");
        put(0xA100, "6000 0000 0000 0000 0000 0001 0000 0000");
        put(0xA110, "C688 0000 0100 B000 3011 C510 0000 0006");
        put(0xA200, "6000 0000 0000 0000 0000 0002 0000 0000");
        put(0xA210, "C688 0000 0100 B200 3112 0040 0000 0000");
        put(0xB000, "0440 0411 0028");
        put(0xB100, "8002 C300");
        let stations = crate::s38_wsc::Stations::shared();
        let rec = vec![0x06, 0x35, 0xF1, 0x11, 0x06, 0x35, 0xC1];
        {
            let mut st = stations.lock().unwrap();
            st.declare((0x30, 5));
            // CPF holds the device: its LU-LU session is bound (a station takes no input
            // without one)
            st.by_key.get_mut(&(0x30, 5)).unwrap().bound = true;
            assert!(st.key((0x30, 5), rec.clone()));
        }
        let channel = S38Channel { wsc: crate::s38_wsc::WorkStationControllers::new(vec![0x30], stations.clone()), ..Default::default() };
        let mut cpu = processor(&m, 2 << 20, channel, crate::observers(())).unwrap();
        let end = cpu.run_to(4_000);
        assert!(matches!(end, Err(Halt::Terminate { reg: 0xC, code: 0x5338 })), "the IOM has its read back and ends: {end:?}");
        assert_eq!(cpu.cpu.mem.ram()[0xA008], 0x28, "the load's answer in its ORE");
        for ore in [0xA000u32, 0xA100, 0xA200] {
            assert_eq!(cpu.cpu.mem.u16(RealAddress::new(ore + 0xE)), 0x0100, "ORE {ore:X}: BSTAT command complete");
        }
        assert_eq!(stations.lock().unwrap().take_output(), vec![((0x30, 5), vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x28])], "the write reached unit 5");
        assert_eq!(&cpu.cpu.mem.ram()[0xB200..0xB200 + rec.len()], &rec[..], "the station's record in the buffer");
        assert_eq!(&cpu.cpu.mem.ram()[0xA21C..0xA220], &[0xC5, 0x00, 0x00, rec.len() as u8], "FOB +C..F: LU-LU unit 5, type 00, the length");
    }

    /// Storage for a FOB the disk carries out with no transfer.
    struct NoIo;
    impl ChannelIo for NoIo {
        fn steps(&self) -> Step {
            Step(0)
        }
        fn time(&self) -> u64 {
            0
        }
        fn read(&mut self, va: VirtualAddress, _: usize) -> Result<Vec<u8>, ChannelStop> {
            Err(ChannelStop(format!("read at {va}")))
        }
        fn write(&mut self, va: VirtualAddress, _: &[u8]) -> Result<(), ChannelStop> {
            Err(ChannelStop(format!("write at {va}")))
        }
        fn tracing(&self) -> bool {
            false
        }
        fn trace(&mut self, _: &str) {}
        fn operator(&mut self, _: &str) {}
    }

    /// The SCA's power-control overlay call (34, cmd/resp 08 01 23) ends with an attention the
    /// channel owes the processor; its RAM load (34 with data, 08 00 43) leaves RAM2 X'1800' =
    /// 0000.
    #[test]
    fn the_scas_power_call_raises_an_attention_and_its_ram_load_completes() {
        let mut ch = S38Channel::default();
        let fob = |control: u8, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: SCA_OU, command: Sca::C34, control, address: VirtualAddress::new(0x6500), bytes: vec![], command_response: cr };
        assert_eq!(ch.sca.fob(&fob(0x80, [0x08, 0x01, 0x23, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert!(ch.sca.attention, "the power call owes an attention");
        assert_eq!(ch.sca.fob(&fob(0x88, [0x08, 0x00, 0x43, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(&ch.sca.ram2[0x1800..0x1802], &[0, 0]);
        let mut other = S38Channel::default();
        other.sca.fob(&fob(0x80, [0x08, 0x09, 0x11, 0, 0, 0]), &mut NoIo).unwrap();
        assert!(!other.sca.attention, "the other overlay calls end on their status");
    }

    /// The power-controller overlay's entry X'0800' (34, cmd/resp 08 00 23) is the system's power
    /// off: no attention, the power off owed to the run, taken once.
    #[test]
    fn the_scas_power_off_call_owes_the_run_its_power_off() {
        let mut ch = S38Channel::default();
        let fob = FobData { at: VirtualAddress::new(0), ou: SCA_OU, command: Sca::C34, control: 0x80, address: VirtualAddress::new(0), bytes: vec![], command_response: [0x08, 0x00, 0x23, 0, 0, 0] };
        assert_eq!(ch.sca.fob(&fob, &mut NoIo), Ok(Bstat::COMPLETE));
        assert!(!ch.sca.attention, "the power off raises no attention");
        assert!(ch.take_power_off(), "the power off is owed to the run");
        assert!(!ch.take_power_off(), "once");
    }

    /// The IOC-load overlay run as a high-level function (34 with no data, entries X'0800' and
    /// X'0802' of overlay 43: a work station controller's vary-on) leaves RAM2 X'1800' = 0080,
    /// the result its caller wants; the 3430's RAM load (with data) still leaves 0000.
    #[test]
    fn a_work_station_controllers_ioc_load_answers_0080() {
        let fob = |control: u8, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: SCA_OU, command: Sca::C34, control, address: VirtualAddress::new(0x6500), bytes: vec![], command_response: cr };
        for entry in [0x00, 0x02] {
            let mut ch = S38Channel::default();
            ch.sca.ram2 = vec![0; 0x10000];
            ch.sca.ram2[0x1800] = 0x0C;
            assert_eq!(ch.sca.fob(&fob(0x80, [0x08, entry, 0x43, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
            assert_eq!(&ch.sca.ram2[0x1800..0x1802], &[0x00, 0x80], "entry {entry:02X}");
            assert!(!ch.sca.attention);
        }
        let mut ch = S38Channel::default();
        ch.sca.fob(&fob(0x88, [0x08, 0x00, 0x43, 0, 0, 0]), &mut NoIo).unwrap();
        assert_eq!(&ch.sca.ram2[0x1800..0x1802], &[0, 0]);
    }

    /// X'21' formats B sectors from its address, along the track and on through the heads: ASI's
    /// two FOBs a cylinder (B = FF from head 0 sector 0, then X'61' from head 7 sector 31) zero
    /// the header and data of all 352 sectors and nothing else; the IDs stay.
    #[test]
    fn a_format_covers_b_sectors_across_the_heads() {
        let img = DiskImage { path: None, bytes: vec![0xAA; DiskImage::BYTES], held: None };
        let mut disk = Disk::default();
        disk.drives[0] = Some(img);
        let fob = |cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: 0x11, command: 0x21, control: 0, address: VirtualAddress::new(0), bytes: vec![], command_response: cr };
        assert_eq!(disk.fob(&fob([0x7F, 0xFF, 0x00, 0x01, 0x65, 0x00]), &mut NoIo), Ok(Bstat::COMPLETE));
        let img = disk.load_source().unwrap();
        let sector = |h, s| &img.bytes[DiskImage::offset(357, h, s).unwrap()..][..DiskImage::SECTOR_BYTES];
        assert!(sector(7, 30)[DiskImage::HEADER_AT..].iter().all(|&b| b == 0), "the 255th sector is formatted");
        assert!(sector(7, 31).iter().all(|&b| b == 0xAA), "the 256th is not");
        assert_eq!(DiskImage::address(0x3E, 0x1D, 0x65), (357, 7, 31));
        assert_eq!(disk.fob(&fob([0x7F, 0x61, 0x3E, 0x1D, 0x65, 0x00]), &mut NoIo), Ok(Bstat::COMPLETE));
        let img = disk.load_source().unwrap();
        for h in 0..DiskImage::HEADS {
            for s in 0..DiskImage::SECTORS {
                let o = DiskImage::offset(357, h, s).unwrap();
                assert!(img.bytes[o..o + DiskImage::ID].iter().all(|&b| b == 0xAA), "ID of head {h} sector {s} kept");
                assert!(img.bytes[o + DiskImage::HEADER_AT..o + DiskImage::SECTOR_BYTES].iter().all(|&b| b == 0), "head {h} sector {s} formatted");
            }
        }
        let next = DiskImage::offset(358, 0, 0).unwrap();
        assert!(img.bytes[next..next + DiskImage::SECTOR_BYTES].iter().all(|&b| b == 0xAA), "cylinder 358 untouched");
    }

    /// Main storage for a FOB that moves data: a flat byte vector from address 0.
    struct MemIo(Vec<u8>);
    impl ChannelIo for MemIo {
        fn steps(&self) -> Step {
            Step(0)
        }
        fn time(&self) -> u64 {
            0
        }
        fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, ChannelStop> {
            let a = va.bits() as usize;
            Ok(self.0[a..a + n].to_vec())
        }
        fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), ChannelStop> {
            let a = va.bits() as usize;
            self.0[a..a + data.len()].copy_from_slice(data);
            Ok(())
        }
        fn tracing(&self) -> bool {
            false
        }
        fn trace(&mut self, _: &str) {}
        fn operator(&mut self, _: &str) {}
    }

    /// MCR Update's copy to SLV1B: 72MD command 01 writes B sectors (complemented)
    /// from the selected diskette's address, on across the track's end to head 1, its data through
    /// the ALE stack; 1A then verifies the same sectors and moves nothing.  A 2D diskette:
    /// cylinder 1 has 15 512-byte sectors a track.
    #[test]
    fn the_72md_writes_across_a_track_end_and_verifies() {
        let mut bytes = vec![0u8; 26 * 128 + 26 * 256 + 76 * 2 * 15 * 512];
        bytes[6 * 128..6 * 128 + 10].copy_from_slice(&[0xE5, 0xD6, 0xD3, 0xF1, 0xE2, 0xD3, 0xE5, 0xF1, 0xC2, 0x40]); // VOL1SLV1B
        let mut m = Magazine { diskettes: vec![Diskette::new(2, bytes)], ..Default::default() };
        let mut io = MemIo(vec![0; 0x3000]);
        // the ALE stack at X'2000': two pages, X'1000' and X'1200'
        io.0[0x2000..0x2010].copy_from_slice(&[0xC3, 0x00, 0, 0, 0, 0, 0x10, 0x00, 0xC3, 0x80, 0, 0, 0, 0, 0x12, 0x00]);
        io.0[0x1000..0x1200].fill(0x11);
        io.0[0x1200..0x1400].fill(0x22);
        let fob = |command: u8, control: u8, address: u64, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command, control, address: VirtualAddress::new(address), bytes: vec![], command_response: cr };
        assert_eq!(m.fob(&fob(Magazine::SELECT, 0, 0, [0x06, 0, 0, 0, 0, 0xAA]), &mut io), Ok(Bstat::COMPLETE));
        // 2 sectors (B = !2) from cylinder 1 head 0 sector 15: the track's last, then head 1's first
        assert_eq!(m.fob(&fob(Magazine::WRITE, 0x04, 0x2000, [0xFE, 0xFD, 0x01, 0x0F, 0x82, 0xAA]), &mut io), Ok(Bstat::COMPLETE));
        let d = &m.diskettes[0];
        assert!(d.sector(1, 0, 15).unwrap().iter().all(|&b| b == 0x11));
        assert!(d.sector(1, 1, 1).unwrap().iter().all(|&b| b == 0x22));
        assert!(d.sector(1, 0, 14).unwrap().iter().all(|&b| b == 0), "the sector before is untouched");
        assert_eq!(m.fob(&fob(Magazine::VERIFY, 0, 0, [0xFF, 0xFD, 0x01, 0x0F, 0x82, 0xAA]), &mut io), Ok(Bstat::COMPLETE));
    }

    /// Load/dump's diskette (GA21-9800-01 p.442: 1K sectors only): a 2D image with 8 x 1024 on
    /// cylinders 1-76; QINIT's load reads a cylinder as one 16-sector transfer, head 0 then head
    /// 1 (cmd/resp E = X'83'); a 512-byte read of that track stops the run.
    #[test]
    fn a_1k_diskette_reads_a_cylinder_in_one_transfer() {
        let mut bytes = vec![0u8; 26 * 128 + 26 * 256 + 76 * 2 * 8 * 1024];
        let base = 26 * 128 + 26 * 256;
        bytes[base + 2 * 16 * 1024..base + 2 * 16 * 1024 + 8 * 1024].fill(0x30); // cylinder 3 head 0
        bytes[base + 2 * 16 * 1024 + 8 * 1024..base + 3 * 16 * 1024].fill(0x31); // cylinder 3 head 1
        let mut m = Magazine { diskettes: vec![Diskette::new(2, bytes)], ..Default::default() };
        let mut io = MemIo(vec![0; 0x6000]);
        // the ALE stack at X'5000': 32 pages from X'1000'
        for k in 0..32usize {
            let a = (0x1000 + 0x200 * k) as u16;
            io.0[0x5000 + 8 * k..0x5008 + 8 * k].copy_from_slice(&[0xC3, if k == 31 { 0x80 } else { 0 }, 0, 0, 0, 0, (a >> 8) as u8, a as u8]);
        }
        let fob = |cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command: Magazine::READ, control: 0x04, address: VirtualAddress::new(0x5000), bytes: vec![], command_response: cr };
        let select = FobData { command: Magazine::SELECT, command_response: [0x06, 0, 0, 0, 0, 0], ..fob([0; 6]) };
        assert_eq!(m.fob(&select, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.fob(&fob([0xFE, 0xEF, 0x03, 0x01, 0x83, 0x00]), &mut io), Ok(Bstat::COMPLETE));
        assert!(io.0[0x1000..0x3000].iter().all(|&b| b == 0x30) && io.0[0x3000..0x5000].iter().all(|&b| b == 0x31));
        assert!(m.fob(&fob([0xFF, 0xFE, 0x03, 0x01, 0x82, 0x00]), &mut io).is_err(), "512-byte read of a 1K track");
    }

    /// CPF's SAVSYS to diskette writes 9 1K sectors through an ALE stack of 18 entries that marks
    /// no last one, in storage an earlier, longer transfer left more entries in, and then not an
    /// ALE at all: the device takes the 18 the 9,216 bytes need (it stopped the run reading on).
    #[test]
    fn an_ale_stack_is_read_only_as_far_as_its_transfer_needs() {
        let mut io = MemIo(vec![0; 0x6000]);
        let ale = |io: &mut MemIo, k: usize, control: u8, page: u32| {
            io.0[0x5000 + 8 * k..0x5008 + 8 * k].copy_from_slice(&[0xC3, control, 0, 0, (page >> 24) as u8, (page >> 16) as u8, (page >> 8) as u8, page as u8]);
        };
        for k in 0..18 {
            // the second carries "end of multiple load" (X'40'), not "last" (X'80')
            ale(&mut io, k, if k == 1 { 0x40 } else { 0 }, 0x1000 + 0x200 * k as u32);
        }
        for k in 18..24 {
            ale(&mut io, k, 0, 0x4000);
        }
        io.0[0x5000 + 8 * 24..0x5008 + 8 * 24].copy_from_slice(&[0x01, 0x4C, 0x00, 0x0E, 0xC6, 0x00, 0x0D, 0x36]);
        let pages = Magazine::ale_stack(VirtualAddress::new(0x5000), 9 * 1024, &mut io).expect("the 18 the transfer needs");
        assert_eq!(pages.len(), 18);
        assert_eq!((pages[0], pages[17]), (VirtualAddress::new(0x1000), VirtualAddress::new(0x1000 + 0x200 * 17)));
        // a last-marked entry still ends the stack, however many bytes are asked for
        ale(&mut io, 2, 0x80, 0x1400);
        assert_eq!(Magazine::ale_stack(VirtualAddress::new(0x5000), 9 * 1024, &mut io).map(|p| p.len()), Ok(3));
        // a transfer longer than the valid entries meets the bad one, named
        assert!(Magazine::ale_stack(VirtualAddress::new(0x5000 + 8 * 3), 22 * 512, &mut io).is_err());
    }

    /// INZDKT FMT(*SAVRST): command 11 formats a data cylinder's track as
    /// 8 x 1024 (IDs C H R N, here 4B 00 01 03), and 19 writes the empty label slots, the arm
    /// back at cylinder 0 (byte A X'34': 75 down); a format naming another size than the
    /// image's track stops the run.
    #[test]
    fn inzdkt_formats_1k_tracks_and_writes_deleted_label_slots() {
        let mut m = Magazine { diskettes: vec![Diskette::new(21, vec![0u8; 26 * 128 + 26 * 256 + 76 * 2 * 8 * 1024])], ..Default::default() };
        assert_eq!(m.diskettes[0].volume, "", "a diskette never initialized names no volume (not six NULs)");
        let mut io = MemIo(vec![0; 0x3000]);
        for k in 0..8usize {
            io.0[0x1000 + 8 * k..0x1004 + 8 * k].copy_from_slice(&[0x4B, 0, k as u8 + 1, 3]);
        }
        io.0[0x2000..0x2080].fill(0xC4);
        let fob = |command: u8, address: u64, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command, control: 0x08, address: VirtualAddress::new(address), bytes: vec![], command_response: cr };
        assert_eq!(m.fob(&fob(Magazine::SELECT, 0, [0x00, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE), "X'00': the first single slot, position 21");
        assert_eq!(m.fob(&fob(Magazine::FORMAT, 0x1000, [0xFE, 0xF7, 0x4B, 0x01, 0x83, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!(m.fob(&fob(Magazine::FORMAT, 0x1000, [0xFF, 0xF0, 0x4B, 0x01, 0x82, 0]), &mut io).unwrap_err().0.contains("wrong layout"), "15 x 512 on a 1K track");
        assert_eq!(m.fob(&fob(Magazine::WRITE_DELETED, 0x2000, [0x34, 0xFE, 0x00, 0x08, 0x00, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!(m.diskettes[0].sector(0, 0, 8).unwrap().iter().all(|&b| b == 0xC4));
    }

    /// The arm: 0C recalibrates it to cylinder 0; each positioned command's byte A (XOR X'7F':
    /// X'80' up, the distance) moves it and must bring it to byte C's cylinder; 2C seeks with
    /// no data.  A seek that misses stops the run, the arm left where it went.
    #[test]
    fn the_72md_arm_keeps_its_cylinder() {
        let mut m = Magazine { diskettes: vec![Diskette::new(2, vec![0u8; 26 * 128 + 26 * 256 + 76 * 2 * 15 * 512])], ..Default::default() };
        let mut io = MemIo(vec![0; 0x3000]);
        let fob = |command: u8, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command, control: 0, address: VirtualAddress::new(0x1000), bytes: vec![], command_response: cr };
        assert_eq!(m.fob(&fob(Magazine::SELECT, [0x06, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.fob(&fob(0x0C, [0x2F, 0, 0, 0, 0, 0xC0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.cylinder, Some(0));
        // up 5 (X'85' XOR X'7F' = X'FA') to cylinder 5, then 2C down 3 (X'03' XOR X'7F' = X'7C') to 2
        assert_eq!(m.fob(&fob(Magazine::READ, [0xFA, 0xFE, 0x05, 0x01, 0x82, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.fob(&fob(Magazine::SEEK, [0x7C, 0, 0x02, 0, 0x82, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.cylinder, Some(2));
        // the same read again: no move (X'7F'), but the arm is at 2, not 5
        let Err(ChannelStop(why)) = m.fob(&fob(Magazine::READ, [0x7F, 0xFE, 0x05, 0x01, 0x82, 0]), &mut io) else { panic!("a seek that missed completed") };
        assert!(why.contains("reaches 2") && why.contains("cylinder 5"), "{why}");
        assert!(m.fob(&fob(Magazine::SEEK, [0x7C, 0, 0x05, 0, 0x82, 0]), &mut io).is_err(), "2C misses too");
        // 04 recalibrates as well; no arm known yet takes the first command's cylinder
        assert_eq!(m.fob(&fob(0x04, [0, 0, 0, 0, 0, 0xC0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.cylinder, Some(0));
        m.cylinder = None;
        assert_eq!(m.fob(&fob(Magazine::READ, [0x7F, 0xFE, 0x09, 0x01, 0x82, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.cylinder, Some(9));
    }

    /// A transfer runs on to head 1 of its cylinder and stops the run past it; byte E must be
    /// the track's format whole: X'00' FM 128 for cylinder 0 head 0, X'81' MFM 256 for its
    /// head 1, X'82' MFM 512 for the rest of a 2D diskette.
    #[test]
    fn a_72md_transfer_stays_on_its_cylinder_and_format() {
        let mut m = Magazine { diskettes: vec![Diskette::new(2, vec![0u8; 26 * 128 + 26 * 256 + 76 * 2 * 15 * 512])], ..Default::default() };
        let mut io = MemIo(vec![0; 0x8000]);
        let fob = |command: u8, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command, control: 0, address: VirtualAddress::new(0x1000), bytes: vec![], command_response: cr };
        assert_eq!(m.fob(&fob(Magazine::SELECT, [0x06, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        // 16 sectors from cylinder 3 head 0 sector 15 (verified, moving no data): 1 on head 0,
        // 15 on head 1
        assert_eq!(m.fob(&fob(Magazine::VERIFY, [0x7F, !16, 0x03, 0x0F, 0x82, 0]), &mut io), Ok(Bstat::COMPLETE));
        // 17: one past head 1's last
        let Err(ChannelStop(why)) = m.fob(&fob(Magazine::VERIFY, [0x7F, !17, 0x03, 0x0F, 0x82, 0]), &mut io) else { panic!("a transfer ran off its cylinder") };
        assert!(why.contains("run off the cylinder after 16"), "{why}");
        assert!(m.fob(&fob(Magazine::WRITE, [0x7F, !17, 0x03, 0x0F, 0x82, 0]), &mut io).is_err(), "a write neither");
        // cylinder 0: head 0 FM 128, head 1 MFM 256, and a run from one to the other is a change of format
        assert_eq!(m.fob(&fob(Magazine::READ, [0x7C, 0xFE, 0x00, 0x07, 0x00, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!(m.fob(&fob(Magazine::READ, [0x7F, 0xFE, 0x00, 0x07, 0x80, 0]), &mut io).unwrap_err().0.contains("format 80 asked"), "MFM 128 on an FM track");
        assert_eq!(m.fob(&fob(Magazine::READ, [0x7F, 0xFE, 0x80, 0x01, 0x81, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!(m.fob(&fob(Magazine::READ, [0x7F, 0xFD, 0x00, 0x1A, 0x00, 0]), &mut io).unwrap_err().0.contains("head 1 is 81"));
        assert!(m.fob(&fob(Magazine::READ, [0xFE, 0xFE, 0x01, 0x01, 0x02, 0]), &mut io).unwrap_err().0.contains("format 02 asked"), "FM 512");
    }

    /// Command 11's data are the track's sector IDs, 8 bytes each (C H R N 00000000): an ID of
    /// another track or size, a sector number twice or zero, or no data address at all stops the
    /// run; the IDs may come in any order (an interleave), each sector they name written zero.
    #[test]
    fn a_72md_format_takes_its_sector_ids() {
        let mut bytes = vec![0x55u8; 26 * 128 + 26 * 256 + 76 * 2 * 8 * 1024];
        bytes[6 * 128..6 * 128 + 4].copy_from_slice(&[0xE5, 0xD6, 0xD3, 0xF1]);
        let mut m = Magazine { diskettes: vec![Diskette::new(21, bytes)], ..Default::default() };
        let mut io = MemIo(vec![0; 0x2000]);
        let ids = |io: &mut MemIo, list: &[[u8; 4]]| {
            io.0[0x1000..0x1100].fill(0);
            for (k, id) in list.iter().enumerate() {
                io.0[0x1000 + 8 * k..0x1004 + 8 * k].copy_from_slice(id);
            }
        };
        let fob = |control: u8, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command: Magazine::FORMAT, control, address: VirtualAddress::new(0x1000), bytes: vec![], command_response: cr };
        assert_eq!(m.fob(&FobData { command: Magazine::SELECT, command_response: [0x00, 0, 0, 0, 0, 0], ..fob(0, [0; 6]) }, &mut io), Ok(Bstat::COMPLETE));
        let track: Vec<[u8; 4]> = [1u8, 5, 2, 6, 3, 7, 4, 8].iter().map(|&r| [0x0A, 0x00, r, 3]).collect();
        ids(&mut io, &track);
        assert_eq!(m.fob(&fob(0x08, [0x7F, !8, 0x0A, 0x01, 0x83, 0]), &mut io), Ok(Bstat::COMPLETE), "an interleave of 2");
        assert!((1..=8).all(|r| m.diskettes[0].sector(10, 0, r).unwrap().iter().all(|&b| b == 0)));
        assert!(m.diskettes[0].sector(10, 1, 1).unwrap().iter().all(|&b| b == 0x55), "head 1 untouched");
        let fails = |m: &mut Magazine, io: &mut MemIo, control: u8| m.fob(&fob(control, [0x7F, !8, 0x0A, 0x01, 0x83, 0]), io).unwrap_err().0;
        assert!(fails(&mut m, &mut io, 0).contains("without its sector IDs"));
        ids(&mut io, &[[0x0A, 0, 1, 3], [0x0B, 0, 2, 3], [0x0A, 0, 3, 2], [0x0A, 0, 4, 3], [0x0A, 0, 5, 3], [0x0A, 0, 6, 3], [0x0A, 0, 7, 3], [0x0A, 0, 8, 3]]);
        assert!(fails(&mut m, &mut io, 0x08).contains("sector IDs 0b000203 0a000302"));
        ids(&mut io, &[[0x0A, 0, 1, 3], [0x0A, 0, 2, 3], [0x0A, 0, 2, 3], [0x0A, 0, 4, 3], [0x0A, 0, 5, 3], [0x0A, 0, 6, 3], [0x0A, 0, 7, 3], [0x0A, 0, 8, 3]]);
        assert!(fails(&mut m, &mut io, 0x08).contains("sector numbers [1, 2, 2,"));
        // a sector past the track's eight stops the format before it writes any: the track
        // keeps what it had
        m.diskettes[0].write(10, 0, 1, &[0x66; 1024]).unwrap();
        ids(&mut io, &[1u8, 2, 3, 4, 5, 6, 7, 9].map(|r| [0x0A, 0, r, 3]));
        assert!(fails(&mut m, &mut io, 0x08).contains("sector 9: past the medium"));
        assert!(m.diskettes[0].sector(10, 0, 1).unwrap().iter().all(|&b| b == 0x66), "sector 1 untouched");
    }

    /// Drive 2, the 62PC at OU X'51': reads and writes at OU X'51' reach its image,
    /// at OU X'11' drive 1's; with no drive 2 a write at X'51' stops the run naming its file.
    #[test]
    fn ou_51_is_drive_2() {
        let mut disk = Disk::default();
        disk.drives[0] = Some(DiskImage { path: None, bytes: vec![0x11; DiskImage::BYTES], held: None });
        disk.drives[1] = Some(DiskImage { path: None, bytes: vec![0x51; DiskImage::BYTES], held: None });
        let mut io = MemIo(vec![0; 0x2000]);
        let fob = |ou: u8, command: u8| FobData { at: VirtualAddress::new(0), ou, command, control: 0, address: VirtualAddress::new(0x1000), bytes: vec![], command_response: [0, 1, 0x02, 0x04, 0x05, 0] };
        assert_eq!(disk.fob(&fob(0x51, 0x02), &mut io), Ok(Bstat::COMPLETE));
        assert!(io.0[0x1000..0x1200].iter().all(|&b| b == 0x51), "OU 51 reads drive 2");
        assert_eq!(disk.fob(&fob(0x11, 0x02), &mut io), Ok(Bstat::COMPLETE));
        assert!(io.0[0x1000..0x1200].iter().all(|&b| b == 0x11), "OU 11 reads drive 1");
        disk.drives[1] = None;
        let Err(ChannelStop(why)) = disk.fob(&fob(0x51, 0x21), &mut io) else { panic!("a format of a missing drive 2 completed") };
        assert!(why.contains("storage/62PC2.img"), "{why}");
    }

    /// Drives 3-6 at OU X'91', X'D1', X'10' and X'50': each OU reads and writes its own drive's
    /// image.  An undeclared drive's OU is no unit's, so a command to it stops the run as an
    /// unknown OU's; drives 1 and 2's OUs are the 62PCs' whether declared or not, and X'50' is
    /// theirs once drive 5 is.
    #[test]
    fn drives_3_to_6_answer_at_their_ous() {
        let mut disk = Disk::default();
        assert!(disk.has(0x11) && disk.has(0x51), "drives 1 and 2's OUs, declared or not");
        assert!(![0x91, 0xD1, 0x10, 0x50].iter().any(|&ou| disk.has(ou)), "no drive 3-6 declared");
        assert!(!disk.has(0x12), "the 72MD's OU");
        // drive 5 declared: X'50' takes the second attachment's set-up without drive 6
        disk.drives[4] = Some(DiskImage { path: None, bytes: Vec::new(), held: None });
        assert!(disk.has(0x10) && disk.has(0x50) && !disk.has(0x91) && !disk.has(0xD1));
        disk.drives[4] = None;
        for (n, &ou) in Disk::OUS.iter().enumerate() {
            disk.drives[n] = Some(DiskImage { path: None, bytes: vec![ou; DiskImage::BYTES], held: None });
            assert!(disk.has(ou));
            assert_eq!(Disk::number(ou), Some(n + 1));
            assert_eq!(Disk::file(n + 1), format!("62PC{}.img", n + 1));
        }
        let mut io = MemIo(vec![0; 0x2000]);
        let fob = |ou: u8, command: u8| FobData { at: VirtualAddress::new(0), ou, command, control: 0, address: VirtualAddress::new(0x1000), bytes: vec![], command_response: [0, 1, 0x02, 0x04, 0x05, 0] };
        for &ou in &Disk::OUS {
            assert_eq!(disk.fob(&fob(ou, 0x02), &mut io), Ok(Bstat::COMPLETE));
            assert!(io.0[0x1000..0x1200].iter().all(|&b| b == ou), "OU {ou:02X} reads its own drive");
        }
        // a write at OU D1 (drive 4), its header through the I/O RAR the AOB loaded, changes
        // drive 4's image alone
        struct Rar(MemIo);
        impl ChannelIo for Rar {
            fn steps(&self) -> Step {
                Step(0)
            }
            fn time(&self) -> u64 {
                0
            }
            fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, ChannelStop> {
                self.0.read(va, n)
            }
            fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), ChannelStop> {
                self.0.write(va, data)
            }
            fn io_rar(&mut self, plus: u8) -> Option<VirtualAddress> {
                (plus == 4).then(|| VirtualAddress::new(0x1800))
            }
            fn tracing(&self) -> bool {
                false
            }
            fn trace(&mut self, _: &str) {}
            fn operator(&mut self, _: &str) {}
        }
        io.0[0x1000..0x1200].fill(0x44);
        io.0[0x1800..0x1808].fill(0);
        let mut io = Rar(io);
        assert_eq!(disk.fob(&fob(0xD1, 0x01), &mut io), Ok(Bstat::COMPLETE));
        // cmd/resp C-E 02 04 05: cylinder 5 head 1 sector 1
        let o = DiskImage::offset(5, 1, 1).unwrap() + DiskImage::DATA_AT;
        assert!(disk.drives[3].as_ref().unwrap().bytes[o..o + 512].iter().all(|&b| b == 0x44), "drive 4 written");
        for n in [0, 1, 2, 4, 5] {
            assert!(disk.drives[n].as_ref().unwrap().bytes[o..o + 512].iter().all(|&b| b == Disk::OUS[n]), "drive {} untouched", n + 1);
        }
        disk.drives[2] = None;
        let Err(ChannelStop(why)) = disk.fob(&fob(0x91, 0x21), &mut io) else { panic!("a format at an undeclared drive 3 completed") };
        assert!(why.contains("storage/62PC3.img"), "{why}");
    }

    /// INZDKT's format IDs through a page chain (control X'0C'): 26 IDs, 208 bytes, from three
    /// pages, the first two entered 64 bytes before their end.  The stack marks no last entry
    /// and its fourth is not an ALE: the 72MD reads the three the IDs need and no more.  The IDs
    /// count down from 26, and each sector they name is written.
    #[test]
    fn a_72md_format_reads_its_ids_through_a_page_chain() {
        let mut m = Magazine { diskettes: vec![Diskette::new(21, vec![0x55u8; 26 * 128 + 26 * 256 + 76 * 2 * 15 * 512])], ..Default::default() };
        let mut io = MemIo(vec![0; 0x6000]);
        let pages = [0x11C0usize, 0x13C0, 0x1600];
        for (k, &page) in pages.iter().enumerate() {
            io.0[0x5000 + 8 * k..0x5008 + 8 * k].copy_from_slice(&[0xC3, 0, 0, 0, 0, 0, (page >> 8) as u8, page as u8]);
        }
        io.0[0x5018..0x5020].copy_from_slice(&[0x01, 0x4C, 0, 0, 0, 0, 0, 0]);
        let ids: Vec<u8> = (1..=26u8).rev().flat_map(|r| [0, 0, r, 0, 0, 0, 0, 0]).collect();
        io.0[0x11C0..0x1200].copy_from_slice(&ids[..64]);
        io.0[0x13C0..0x1400].copy_from_slice(&ids[64..128]);
        io.0[0x1600..0x1650].copy_from_slice(&ids[128..]);
        let fob = |command: u8, control: u8, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command, control, address: VirtualAddress::new(0x5000), bytes: vec![], command_response: cr };
        assert_eq!(m.fob(&fob(Magazine::SELECT, 0, [0x00, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.fob(&fob(Magazine::FORMAT, 0x0C, [0x7F, !26, 0x00, 0x01, 0x00, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!((1..=26).all(|r| m.diskettes[0].sector(0, 0, r).unwrap().iter().all(|&b| b == 0)), "every sector the IDs name");
        assert!(m.diskettes[0].sector(0, 1, 1).unwrap().iter().all(|&b| b == 0x55), "head 1 untouched");
    }

    /// The arm stops at cylinders 0 and 76: a seek past either misses, stops the run, and leaves
    /// the arm at the end it reached, where the next command finds it.
    #[test]
    fn the_72md_arm_stops_at_its_end_cylinders() {
        let mut m = Magazine::default();
        let mut io = MemIo(vec![0; 0x1000]);
        let seek = |a: u8, cyl: u8| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command: Magazine::SEEK, control: 0, address: VirtualAddress::new(0), bytes: vec![], command_response: [a, 0, cyl, 0, 0x82, 0] };
        m.cylinder = Some(0);
        // up 127 (X'FF' XOR X'7F' = X'80') toward 76
        assert!(m.fob(&seek(0x80, 76), &mut io).unwrap_err().0.contains("reaches 127"));
        assert_eq!(m.cylinder, Some(76));
        assert_eq!(m.fob(&seek(0xFF, 76), &mut io), Ok(Bstat::COMPLETE), "no move: the arm is at 76");
        // down 127 (X'7F' XOR X'7F' = X'00') toward 0
        assert!(m.fob(&seek(0x00, 0), &mut io).unwrap_err().0.contains("reaches -51"));
        assert_eq!(m.cylinder, Some(0));
        assert_eq!(m.fob(&seek(0x7F, 0), &mut io), Ok(Bstat::COMPLETE), "no move: the arm is at 0");
    }

    /// The arm belongs to the drive, not the diskette: a select (74) and the operator's change
    /// of a magazine leave it where it stands (a choice: whether the 72MD recalibrates after its
    /// carriage moves is not known; SM1's and CPF's FOBs seek as if it does not).
    #[test]
    fn the_72md_arm_stays_across_a_diskette_change() {
        let disk = |position: u8| Diskette::new(position, vec![0u8; 26 * 128 + 26 * 256 + 76 * 2 * 15 * 512]);
        let mut m = Magazine { diskettes: vec![disk(1), disk(2)], ..Default::default() };
        let mut io = MemIo(vec![0; 0x2000]);
        let fob = |command: u8, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command, control: 0, address: VirtualAddress::new(0x1000), bytes: vec![], command_response: cr };
        assert_eq!(m.fob(&fob(Magazine::SELECT, [0x05, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.fob(&fob(0x0C, [0x2F, 0, 0, 0, 0, 0xC0]), &mut io), Ok(Bstat::COMPLETE));
        // up 30 (X'9E' XOR X'7F' = X'E1')
        assert_eq!(m.fob(&fob(Magazine::SEEK, [0xE1, 0, 30, 0, 0x82, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.fob(&fob(Magazine::SELECT, [0x06, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.cylinder, Some(30));
        m.change(Location::M1, vec![disk(2)]).unwrap();
        assert_eq!(m.cylinder, Some(30));
        assert_eq!(m.fob(&fob(Magazine::READ, [0x7F, 0xFE, 30, 0x01, 0x82, 0]), &mut io), Ok(Bstat::COMPLETE), "no move: still at 30");
    }

    /// Diskette 1 (a 512,512-byte image) is FM 26 x 128 on every track: its data cylinders take
    /// X'00' on both heads and refuse MFM.  A first sector of 0 is past the medium, and a format
    /// that names some of a track's sectors leaves the others as they were.
    #[test]
    fn diskette_1_is_fm_throughout_and_a_format_writes_only_its_sectors() {
        let mut m = Magazine { diskettes: vec![Diskette::new(21, vec![0x55u8; 512_512])], ..Default::default() };
        let mut io = MemIo(vec![0; 0x2000]);
        let fob = |command: u8, control: u8, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command, control, address: VirtualAddress::new(0x1000), bytes: vec![], command_response: cr };
        assert_eq!(m.fob(&fob(Magazine::SELECT, 0, [0x00, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        // 2 sectors from cylinder 40 head 0 sector 26: on to head 1, FM both
        assert_eq!(m.fob(&fob(Magazine::READ, 0, [0x7F, 0xFD, 40, 26, 0x00, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!(m.fob(&fob(Magazine::READ, 0, [0x7F, 0xFE, 40 | 0x80, 1, 0x80, 0]), &mut io).unwrap_err().0.contains("format 80 asked"));
        assert!(m.fob(&fob(Magazine::READ, 0, [0x7F, 0xFE, 40, 0, 0x00, 0]), &mut io).unwrap_err().0.contains("sector 0: past the medium"));
        // a format of sectors 1-4 of the 26
        for r in 1..=4u8 {
            io.0[0x1000 + 8 * (r as usize - 1)..0x1004 + 8 * (r as usize - 1)].copy_from_slice(&[40, 0, r, 0]);
        }
        assert_eq!(m.fob(&fob(Magazine::FORMAT, 0x08, [0x7F, !4, 40, 0x01, 0x00, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!((1..=4).all(|r| m.diskettes[0].sector(40, 0, r).unwrap().iter().all(|&b| b == 0)));
        assert!((5..=26).all(|r| m.diskettes[0].sector(40, 0, r).unwrap().iter().all(|&b| b == 0x55)), "the rest as they were");
    }

    /// CPF's own 72MD FOBs for INZDKT, SAVLIB, DSPDKT and RSTLIB on one diskette in I/O slot 1
    /// (`testdata/72md/cpf-diskette-s1.fobs`: each FOB's command and command/response bytes, as
    /// the driver issued them) replayed against a blank diskette of the 1K format.  Every one
    /// completes: the arm's seeks from the recalibrates on, the formats (their IDs C H R N
    /// composed from the FOB, as INZDKT gives them), the transfers within their cylinders.  Each
    /// write puts its sectors' own addresses in them, counted here from the FOB's bytes (26 a
    /// track for X'00' and X'81', 8 for X'83'); a read must return those sectors so, and zeros
    /// for a sector not written since its track's format.
    #[test]
    fn cpfs_diskette_commands_replay_against_a_blank_diskette() {
        const FOBS: &str = include_str!("../testdata/72md/cpf-diskette-s1.fobs");
        let mut m = Magazine { diskettes: vec![Diskette::new(21, vec![0u8; 1_255_168])], ..Default::default() };
        let mut io = MemIo(vec![0; 0x7000]);
        // the ALE stack at X'6000': 32 pages, X'1000' on, the last marked; so the data are one
        // run of bytes from X'1000'
        for k in 0..32usize {
            let a = 0x1000 + 0x200 * k;
            io.0[0x6000 + 8 * k..0x6008 + 8 * k].copy_from_slice(&[0xC3, if k == 31 { 0x80 } else { 0 }, 0, 0, 0, 0, (a >> 8) as u8, a as u8]);
        }
        let extent = |cr: [u8; 6]| -> Vec<(u8, u8, u8, usize)> {
            let (per, size) = match cr[4] {
                0x00 => (26, 128),
                0x81 => (26, 256),
                0x83 => (8, 1024),
                e => panic!("format {e:02X} in the fixture"),
            };
            let (cyl, mut head, mut sector) = (cr[2] & 0x7F, cr[2] >> 7, cr[3]);
            (0..usize::from(!cr[1]))
                .map(|_| {
                    if sector > per {
                        (head, sector) = (head + 1, 1);
                    }
                    sector += 1;
                    (cyl, head, sector - 1, size)
                })
                .collect()
        };
        let pattern = |(c, h, s, size): (u8, u8, u8, usize)| -> Vec<u8> {
            let mut b = vec![s; size];
            b[..4].copy_from_slice(&[c, h, s, 0xA5]);
            b
        };
        let mut written = std::collections::HashSet::new();
        let (mut section, mut fobs, mut matched) = ("", 0, 0);
        for (n, line) in FOBS.lines().enumerate() {
            if let Some(command) = line.strip_prefix("# ") {
                section = command;
                continue;
            }
            let (command, cr) = line.split_once(' ').expect("command and cmd/resp");
            let command = u8::from_str_radix(command, 16).unwrap();
            let r: [u8; 6] = std::array::from_fn(|k| u8::from_str_radix(&cr[2 * k..2 * k + 2], 16).unwrap());
            match command {
                Magazine::WRITE | Magazine::WRITE_DELETED => {
                    let data: Vec<u8> = extent(r).into_iter().flat_map(pattern).collect();
                    io.0[0x1000..0x1000 + data.len()].copy_from_slice(&data);
                    written.extend(extent(r).into_iter().map(|x| (x.0, x.1, x.2)));
                }
                Magazine::FORMAT => {
                    let (cyl, head, n) = (r[2] & 0x7F, r[2] >> 7, r[4] & 3);
                    for k in 0..usize::from(!r[1]) {
                        io.0[0x1000 + 8 * k..0x1008 + 8 * k].copy_from_slice(&[cyl, head, k as u8 + 1, n, 0, 0, 0, 0]);
                    }
                    written.retain(|&(c, h, _)| (c, h) != (cyl, head));
                }
                _ => {}
            }
            let data = matches!(command, 0x01 | 0x02 | 0x11 | 0x19 | 0x32);
            let fob = FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command, control: if data { 0x0C } else { 0 }, address: VirtualAddress::new(if data { 0x6000 } else { 0 }), bytes: vec![], command_response: r };
            assert_eq!(m.fob(&fob, &mut io), Ok(Bstat::COMPLETE), "line {}, {line}, of {section}", n + 1);
            fobs += 1;
            if matches!(command, Magazine::READ | Magazine::READ_32) {
                let mut at = 0x1000;
                for x in extent(r) {
                    let was = written.contains(&(x.0, x.1, x.2));
                    let want = if was { pattern(x) } else { vec![0; x.3] };
                    assert!(io.0[at..at + x.3] == want[..], "line {}, {line}, of {section}: cylinder {} head {} sector {} reads {:02x?}", n + 1, x.0, x.1, x.2, &io.0[at..at + 4]);
                    matched += usize::from(was);
                    at += x.3;
                }
            }
        }
        assert_eq!(fobs, 787);
        assert_eq!(matched, 379, "sectors read back as written: RSTLIB's 149, and the labels");
    }

    /// The operator changes a magazine or an I/O slot while the machine runs: the location's
    /// diskettes out, the new ones in, whether or not the carriage stands at it; the next read
    /// of the position finds the new diskette.
    #[test]
    fn a_magazine_changes_between_operations() {
        let label = |vol: &str| {
            let mut b = vec![0u8; 512_512];
            let text: Vec<u8> = format!("{vol:<6}").chars().map(|c| solstice_formats::ebcdic::cp037_byte(c).unwrap()).collect();
            b[6 * 128 + 4..6 * 128 + 10].copy_from_slice(&text);
            b
        };
        let mut m = Magazine { diskettes: vec![Diskette::new(1, label("SLV1A")), Diskette::new(11, label("SLV2A"))], ..Default::default() };
        let mut io = MemIo(vec![0; 0x4000]);
        let fob = |command: u8, cr: [u8; 6]| FobData { at: VirtualAddress::new(0), ou: Magazine::OU, command, control: 0, address: VirtualAddress::new(0x3000), bytes: vec![], command_response: cr };
        let read = |m: &mut Magazine, io: &mut MemIo| m.fob(&fob(Magazine::READ, [0x7F, 0xFE, 0x00, 0x07, 0x00, 0x00]), io);
        assert_eq!("*m2".parse::<Location>(), Ok(Location::M2));
        assert_eq!("S3".parse::<Location>(), Ok(Location::Slot(3)));
        assert!("M3".parse::<Location>().is_err());
        assert_eq!(Location::of(21), Some(Location::Slot(1)));
        // position 11 selected and read: the carriage stays there; magazine 2 changes under it
        assert_eq!(m.fob(&fob(Magazine::SELECT, [0x12, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(read(&mut m, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.at_window(), Some(11));
        let out = m.change(Location::M2, vec![Diskette::new(11, label("SAV"))]).unwrap();
        assert_eq!(out.iter().map(|d| d.volume.as_str()).collect::<Vec<_>>(), ["SLV2A"]);
        assert_eq!(read(&mut m, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(m.reads.last().map(|r| r.0.as_str()), Some("SAV"));
        assert!(m.change(Location::M1, vec![Diskette::new(21, label("X"))]).unwrap_err().contains("not M1's"));
        // magazine 1 emptied: a read of position 1 stops, named (the 72MD's answer is not known)
        assert_eq!(m.change(Location::M1, vec![]).unwrap().len(), 1);
        assert_eq!(m.fob(&fob(Magazine::SELECT, [0x05, 0, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert!(read(&mut m, &mut io).unwrap_err().0.contains("no diskette in position 1"));
        assert_eq!(m.diskettes.iter().map(|d| d.position).collect::<Vec<_>>(), [11]);
    }

    /// Command 74's byte A, SM1's table: X'05'-X'0E' magazine 1's slots 1-10, X'12'-X'1B'
    /// magazine 2's, 11-20 (`11SLV2ADS6` is selected with X'12'), X'00'-X'02' the single slots.
    #[test]
    fn select_names_both_magazines() {
        assert_eq!(Magazine::position(0x05), Some(1));
        assert_eq!(Magazine::position(0x0E), Some(10));
        assert_eq!(Magazine::position(0x12), Some(11));
        assert_eq!(Magazine::position(0x1B), Some(20));
        assert_eq!(Magazine::position(0x00), Some(21));
        assert_eq!(Magazine::position(0x02), Some(23));
        for a in [0x03, 0x04, 0x0F, 0x11, 0x1C, 0x2B] {
            assert_eq!(Magazine::position(a), None, "{a:02X}");
        }
    }

    /// The default console screen logs the FOB in hex and EBCDIC and completes it.
    #[test]
    fn the_trace_screen_logs_the_console_fob() {
        let mut cpu = processor(&smoke_image(), 2 << 20, S38Channel::default(), crate::observers(())).unwrap();
        cpu.trace_on(Box::new(()));
        let _ = cpu.run_to(1_000);
        let trace = cpu.take_trace_lines().join("\n");
        assert!(trace.contains("CONSOLE OU 02 FOB command 01 data 00000100B000 (5 bytes) cmd/resp 000000000005: c8c5d3d3d6 'HELLO'"), "{trace}");
        assert!(cpu.take_operator_notes().iter().any(|n| n == "CONSOLE (OU 02 command 01): 'HELLO'"));
    }

    /// A diskette given by its ImageDisk file is that file: a write to a sector stored in full
    /// lands in place at once, one that grows a record lands when the command flushes it (in
    /// place, no copy left), and the file read back holds both; a file that does not open for
    /// writing refuses the write, and a raw image is refused at the open.
    #[test]
    fn a_diskettes_writes_go_to_its_imagedisk_file_and_a_read_only_file_refuses_them() {
        use solstice_formats::imd;
        let dir = std::env::temp_dir().join(format!("solstice-72md-imd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("blank.imd");
        std::fs::write(&path, imd::blank(imd::Format::TwoD512, "IMD 1.18: 01/01/2026 00:00:00\r\n").encode()).unwrap();
        let mut d = Diskette::open(21, &path).unwrap();
        assert!(!d.read_only());
        assert_eq!(d.bytes.len(), 1_177_344);
        assert!(d.write(1, 0, 1, &[0x5A; 512]).unwrap());
        let on_disk = imd::to_raw(&std::fs::read(&path).unwrap()).unwrap();
        assert!(on_disk[26 * 128 + 26 * 256..][..512].iter().all(|&b| b == 0x5A), "in place, before any flush");
        drop(d);
        // an archived diskette's sector stored as one byte grows: in the file at the flush
        let mut img = imd::Image::parse(&std::fs::read(&path).unwrap()).unwrap();
        img.tracks[2].records[1] = imd::Record { number: 2, kind: 2, stored: vec![0xE5] };
        let f = img.encode();
        std::fs::write(&path, &f).unwrap();
        let mut d = Diskette::open(21, &path).unwrap();
        assert!(d.write(1, 0, 2, &[0x77; 512]).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), f, "a grown record waits for the flush");
        d.flush().unwrap();
        let on_disk = imd::to_raw(&std::fs::read(&path).unwrap()).unwrap();
        assert!(on_disk[26 * 128 + 26 * 256 + 512..][..512].iter().all(|&b| b == 0x77), "written at the flush");
        assert_eq!(on_disk, d.bytes, "the file is the diskette");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "the copy the flush made is gone");
        drop(d);
        // read-only on the host: refused, the file and the diskette unchanged
        let mut perm = std::fs::metadata(&path).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&path, perm.clone()).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut d = Diskette::open(21, &path).unwrap();
        if d.read_only() {
            let bytes = d.bytes.clone();
            let e = d.write(1, 0, 3, &[1; 512]).unwrap_err();
            assert!(e.to_string().contains("read-only on the host"), "{e}");
            assert_eq!((std::fs::read(&path).unwrap(), d.bytes.clone()), (before, bytes));
        } else {
            eprintln!("the read-only file opened for writing regardless (running as root?)");
        }
        drop(d);
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(&path, perm).unwrap();
        // a raw image is not a diskette
        std::fs::write(dir.join("raw.img"), vec![0u8; 512_512]).unwrap();
        assert!(Diskette::open(1, &dir.join("raw.img")).unwrap_err().contains("not an ImageDisk file"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 62PC drive's file is held while the drive is: a second open is refused, by the same
    /// name or another (a hard link), before anything is written to it; the drive's writes land
    /// in the file through the hold; and the file opens again once the drive is let go (#444).
    #[test]
    fn a_62pc_image_is_held_while_its_drive_is() {
        let dir = std::env::temp_dir().join(format!("solstice-62pc-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (p, link) = (dir.join("62PC1.img"), dir.join("other-62PC1.img"));
        let mut img = DiskImage::open(&p).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), DiskImage::BYTES as u64, "a new drive is made whole");
        std::fs::hard_link(&p, &link).unwrap();
        for again in [&p, &link] {
            let e = DiskImage::open(again).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock, "{e}");
            assert!(e.to_string().contains("in use"), "{e}");
        }
        let o = DiskImage::offset(3, 2, 1).unwrap();
        img.bytes[o..o + DiskImage::SECTOR_BYTES].fill(0x5A);
        img.persist(o, DiskImage::SECTOR_BYTES).unwrap();
        let clone = img.clone();
        drop(img);
        assert_eq!(DiskImage::open(&p).unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "a clone keeps the hold");
        drop(clone);
        let again = DiskImage::open(&link).expect("let go, the file opens by either name");
        assert!(again.bytes[o..o + DiskImage::SECTOR_BYTES].iter().all(|&b| b == 0x5A), "the write landed in the file");
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A writable diskette's file is locked while it is in the drive: a second open is refused,
    /// and the lock goes with the diskette.  In one drive a writable file is in one place: named
    /// twice it is refused; loaded again where it is, it is moved, not opened again.  A read-only
    /// file may be in several places.
    #[test]
    fn a_writable_diskette_is_in_one_place_of_one_drive_at_a_time() {
        use solstice_formats::imd;
        let dir = std::env::temp_dir().join(format!("solstice-72md-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b, r) = (dir.join("a.imd"), dir.join("b.imd"), dir.join("r.imd"));
        for p in [&a, &b, &r] {
            std::fs::write(p, imd::blank(imd::Format::One, "IMD 1.18: 01/01/2026 00:00:00\r\n").encode()).unwrap();
        }
        let first = Diskette::open(21, &a).unwrap();
        assert!(Diskette::open(22, &a).unwrap_err().contains("in use"), "the lock refuses a second open");
        drop(first);
        let again = Diskette::open(22, &a).unwrap();
        drop(again);
        let mut m = Magazine::default();
        m.load(Location::M1, &[(1, a.clone()), (2, b.clone())]).unwrap();
        assert!(m.load(Location::Slot(1), &[(21, a.clone())]).unwrap_err().contains("already in M1.1 of this drive"));
        assert!(m.load(Location::M2, &[(11, b.clone()), (12, b.clone())]).unwrap_err().contains("already in M1.2"));
        // M1 loaded again from the same files, in other slots: moved, nothing taken out
        let out = m.load(Location::M1, &[(1, b.clone()), (3, a.clone())]).unwrap();
        assert!(out.is_empty(), "{out:?}");
        assert_eq!(m.diskettes.iter().map(|d| (d.position, d.canonical().map(|p| p.to_path_buf()))).collect::<Vec<_>>(), [(1, Some(std::fs::canonicalize(&b).unwrap())), (3, Some(std::fs::canonicalize(&a).unwrap()))]);
        // a read-only file in two places
        let mut perm = std::fs::metadata(&r).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&r, perm.clone()).unwrap();
        if solstice_media::s38_diskette::access(&r) == Ok(solstice_media::s38_diskette::Access::ReadOnly) {
            m.load(Location::Slot(1), &[(21, r.clone())]).unwrap();
            m.load(Location::Slot(2), &[(22, r.clone())]).unwrap();
        }
        // out of the drive, the lock is gone
        m.load(Location::M1, &[]).unwrap();
        drop(Diskette::open(1, &a).unwrap());
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(&r, perm).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
