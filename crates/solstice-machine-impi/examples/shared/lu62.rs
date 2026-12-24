//! What a station at the far end of a link says as an LU 6.2 node, whatever the link is: the
//! BINDs it sends and accepts, the change of number of sessions, the attach of the distribution
//! service, a chain sent with its pacing kept and a chain taken.  The units are path
//! information units (format 2 header, request header, request unit); the link carries them.

use solstice_lan_iop::sdlc::ebcdic_name;

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A BIND for a session between two type 6.2 logical units, as one system sends it to
/// another over a line like this one: the station is the secondary, so the session's
/// identifier is its to give in the upper half.
pub fn bind(from: &str, to: &str, mode: &str, session: u8, protocols: u8) -> Option<Vec<u8>> {
    let (from, to) = (ebcdic_name(from)?, ebcdic_name(to)?);
    let mut mode = if mode.eq_ignore_ascii_case("blank") { Vec::new() } else { ebcdic_name(mode)? };
    mode.resize(8, 0x40);
    let service = mode == ebcdic_name("SNASVCMG")?;
    let named = |key: &[u8], what: &[u8]| [&[(key.len() + what.len()) as u8][..], key, what].concat();
    let mut user = vec![0x00];
    user.extend(named(&[0x02], &mode));
    user.extend(named(&[0x03, 0x01], &[0x40, 0x12, 0x25, 0x0B, 0x97, 0x72, 0xE0 + session]));
    user.extend(named(&[0x04], &from));
    let mut out = vec![0x2F, 0x00, session, 0x02, 0x00, 0x00, 0x6B, 0x85, 0x00];
    out.extend([0x31, 0x00, 0x13, 0x07, 0xB0, 0xB0, 0x51, protocols]);
    out.extend(if service { [0x07, 0x87, 0x86, 0x86, 0x87, 0x07] } else { [0x03, 0x83, 0x86, 0x86, 0x83, 0x03] });
    out.extend([0x06, 0x02, 0, 0, 0, 0, 0, 0, 0, 0x80, 0x43, 0x00, 0x00]);
    out.push(from.len() as u8);
    out.extend(&from);
    out.push(user.len() as u8);
    out.extend(user);
    out.push(0x00);
    out.push(to.len() as u8);
    out.extend(&to);
    if protocols & 0x02 == 0 {
        return Some(out);
    }
    // the session's own identifier in the network, and the class of service asked for
    let id = [&[0xDC, 0x4B, 0x35, 0x2F, 0xFE, 0x8D, 0x1A, 0xD0 + session, from.len() as u8][..], &from].concat();
    out.extend([&[0x60, id.len() as u8][..], &id].concat());
    out.extend([0x2C, 0x0A, if service { 0x04 } else { 0x01 }, 0x08, 0x7B, 0xC3, 0xD6, 0xD5, 0xD5, 0xC5, 0xC3, 0xE3]);
    Some(out)
}

/// What a logical unit that wants sessions of the blank mode sends in answer to `info`, a
/// request or response of the other's: a pacing message for each request that asks for one;
/// when the service session is bound, the change of the number of sessions (8, 4 for each
/// to start); when that is answered, that it starts no more on the service session, and the
/// BIND of a session of the blank mode.
pub fn in_answer(info: &[u8], from: &str, to: &str, protocols: u8) -> Vec<(&'static str, Vec<u8>)> {
    let mut out = Vec::new();
    let [th0, _, to_us, from_them, _, _, rh0, rh1, _, ru @ ..] = info else { return out };
    let (request, expedited) = (rh0 & 0x80 == 0, th0 & 0x01 != 0);
    if request && !expedited && rh1 & 0x01 != 0 {
        out.push(("a pacing message", vec![th0 & 0x02 | 0x2D, 0x00, *from_them, *to_us, 0, 0, 0x83, 0x01, 0x00, 0x00, 0x00, 0x03]));
    }
    let service = (*to_us, *from_them) == (0x02, 0x01);
    if !request && rh1 & 0x10 == 0 && ru.first() == Some(&0x31) && service {
        let mut cnos = vec![0x2E, 0x00, 0x01, 0x02, 0x00, 0x01, 0x0B, 0x91, 0x20];
        cnos.extend([0x0C, 0x05, 0x02, 0xFF, 0x00, 0x03, 0xD0, 0x00, 0x00, 0x02, 0x06, 0xF1]);
        cnos.extend([0x00, 0x19, 0x12, 0x10, 0x02, 0, 0, 0, 0, 0x00, 0x08, 0x00, 0x04, 0x00, 0x04, 0x00, 0x08]);
        cnos.extend([0x40; 8]);
        out.push(("the change of the number of sessions", cnos));
    }
    // the blank mode's session is bound: the distribution service's receiving program is attached
    if !request && rh1 & 0x10 == 0 && ru.first() == Some(&0x31) && (*to_us, *from_them) == (0x02, 0x02) {
        if let Some(name) = ebcdic_name(from) {
            let unit_of_work = [&[name.len() as u8][..], &name, &[0xE3, 0xA1, 0x2A, 0x0C, 0x00, 0xCF, 0x00, 0x01]].concat();
            let mut attach = vec![0x00, 0x05, 0x02, 0xFF, 0x00, 0x03, 0xD0, 0x00, 0x40, 0x04, 0x21, 0xF0, 0xF0, 0xF2, 0x00];
            attach.push(unit_of_work.len() as u8);
            attach.extend(unit_of_work);
            attach.extend([0x08, 0xB0, 0x40, 0x12, 0x25, 0x04, 0xBB, 0x62, 0x8F]);
            attach[0] = attach.len() as u8;
            out.push(("the attach of the distribution service's receiving program", [&[0x2E, 0x00, 0x02, 0x02, 0x00, 0x01, 0x0A, 0x91, 0x00][..], &attach].concat()));
        }
    }
    // refused with an error message to come: the chain is ended and the turn given, to hear it
    if !request && rh1 & 0x10 != 0 && ru.starts_with(&[0x08, 0x46]) {
        out.push(("the end of the chain, and the turn", vec![0x2E, 0x00, *from_them, *to_us, 0x00, 0x02, 0x01, 0x91, 0x20]));
    }
    if request && service && ru.len() >= 5 && ru[2..4] == [0x12, 0x10] {
        out.push(("no more brackets on the service session", vec![0x2E, 0x00, 0x01, 0x02, 0x00, 0x02, 0x4B, 0x91, 0x00, 0x70]));
        if ru[4] & 0x08 != 0 {
            if let Some(b) = bind(from, to, "blank", 2, protocols) {
                out.push(("the BIND of a session of the blank mode", b));
            }
        }
    }
    out
}

/// A chain being sent behind the attach: a message unit in request units of 512 bytes, as
/// many at a time as the other's last pacing message allows.
pub struct Chain {
    pub data: Vec<u8>,
    pub at: usize,
    pub number: u16,
    pub confirmed: bool,
    /// Pacing, as the receiver counts it: the requests the window in use still holds, and the
    /// size of the next window once the other's pacing message has given it.  A window's first
    /// request asks for the one after it; a request sent inside a window does not.
    pub left: usize,
    pub next: Option<usize>,
    /// The conversation's end waits for a window.
    pub ending: bool,
}

impl Chain {
    /// The pacing indicator for one more request, or `None` while the window in use is spent
    /// and no pacing message has given the next.
    pub fn pace(&mut self) -> Option<u8> {
        if self.left > 0 {
            self.left -= 1;
            return Some(0x00);
        }
        let next = self.next.take()?;
        self.left = next.saturating_sub(1);
        Some(0x01)
    }

    /// The request units the windows allow now, the chain's last asking for the other's
    /// confirmation; then the conversation's end, if it waits.
    pub fn more(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while self.at < self.data.len() {
            let Some(pacing) = self.pace() else { return out };
            let end = (self.at + 512).min(self.data.len());
            let rh = if end == self.data.len() { [0x01, 0xA0 | pacing, 0x00] } else { [0x00, 0x90 | pacing, 0x00] };
            let [hi, lo] = self.number.to_be_bytes();
            out.push([&[0x2E, 0x00, 0x02, 0x02, hi, lo][..], &rh, &self.data[self.at..end]].concat());
            (self.at, self.number) = (end, self.number + 1);
        }
        if self.ending {
            if let Some(pacing) = self.pace() {
                self.ending = false;
                let [hi, lo] = self.number.to_be_bytes();
                out.push(vec![0x2E, 0x00, 0x02, 0x02, hi, lo, 0x4B, 0x90 | pacing, 0x01, 0x04, 0x00, 0x06, 0x00, 0x00]);
            }
        }
        out
    }
}

/// What a logical unit sends in answer to the sessions the other one starts (their requests
/// carry the other's half of the session identifiers: bit X'02' of the first byte off): a BIND
/// and an UNBIND are accepted, the change of the number of sessions is agreed to as asked,
/// "no more brackets" is said back, and a conversation's chain is taken -- its attach apart --
/// into `taken`, and confirmed at its end if the other asks.  `numbers` holds the number of
/// the station's last request on each session.
pub fn in_answer_to_theirs(info: &[u8], own: &str, taken: &mut Option<Vec<u8>>, numbers: &mut std::collections::HashMap<(u8, u8), u16>) -> Vec<(&'static str, Vec<u8>)> {
    let mut out = Vec::new();
    let [th0, _, to_us, from_them, n0, n1, rh0, rh1, _, ru @ ..] = info else { return out };
    if th0 & 0x02 != 0 || rh0 & 0x80 != 0 {
        return out;
    }
    let back = |expedited: bool| vec![0x2C | u8::from(expedited), 0x00, *from_them, *to_us];
    let mut request = |rh: [u8; 3], ru: &[u8]| {
        let n = numbers.entry((*to_us, *from_them)).or_insert(0);
        *n += 1;
        [&back(false)[..], &n.to_be_bytes(), &rh, ru].concat()
    };
    match rh0 & 0x60 {
        // session control
        0x60 if ru.first() == Some(&0x31) && ru.len() > 27 => {
            // the BIND again with its windows left to adaptive pacing, no name for the other
            // unit, the mode's name and this unit's own, and the session's identifier
            let mut r = ru[..26].to_vec();
            (r[8], r[9], r[12], r[13]) = (0x00, 0x80, 0x80, 0x00);
            let names = 27 + usize::from(ru[26]);
            let user = names + 1 + usize::from(*ru.get(names).unwrap_or(&0));
            let (data, rest) = (ru.get(user + 1..user + 1 + usize::from(*ru.get(user).unwrap_or(&0))).unwrap_or(&[]), ru.get(user + 1 + usize::from(*ru.get(user).unwrap_or(&0))..).unwrap_or(&[]));
            let mut mine = vec![0x00];
            let own_name = ebcdic_name(own);
            let mut instance = vec![0x02, 0x03, 0x02];
            let mut at = 1;
            while at + 1 < data.len() && data[0] == 0x00 {
                let l = usize::from(data[at]);
                let field = &data[at..(at + 1 + l).min(data.len())];
                match data[at + 1] {
                    0x02 => mine.extend(field),
                    // the session's instance: an identifier of the older form goes back as it
                    // came, marked by which unit's name is the greater; the newer form's is
                    // answered without its string
                    0x03 if field.len() > 2 && field[2] == 0x00 => {
                        let theirs = ru.get(names + 1..names + 1 + usize::from(ru[names])).unwrap_or(&[]);
                        let greater = own_name.as_deref().is_some_and(|mine| theirs > mine);
                        instance = [&[field[0], 0x03, if greater { 0xF0 } else { 0x00 }][..], &field[3..]].concat();
                    }
                    _ => {}
                }
                at += 1 + l;
            }
            mine.extend(instance);
            if let Some(name) = own_name {
                mine.push(name.len() as u8 + 1);
                mine.push(0x05);
                mine.extend(name);
            }
            r.extend([0x00, 0x00, mine.len() as u8]);
            r.extend(mine);
            r.extend([0x00, 0x00]);
            // behind the other names: the vectors, of which the session's identifier goes back
            let vectors = rest.get(2 + usize::from(*rest.get(1).unwrap_or(&0))..).unwrap_or(&[]);
            if vectors.first() == Some(&0x60) && vectors.len() >= 2 + usize::from(vectors[1]) {
                r.extend(&vectors[..2 + usize::from(vectors[1])]);
            }
            numbers.remove(&(*to_us, *from_them));
            // a BIND that asks for pacing is owed a window of BINDs first, on the identifiers
            // kept for it (0 and 1, the other's half)
            if rh1 & 0x01 != 0 {
                out.push(("a window of BINDs", vec![0x2D, 0x00, 0x01, 0x00, 0, 0, 0x83, 0x01, 0x00, 0x00, 0x00, 0x02]));
            }
            out.push(("the BIND accepted", [&back(true)[..], &[*n0, *n1, 0xEB, 0x80, 0x00], &r].concat()));
        }
        0x60 if ru.first() == Some(&0x32) => out.push(("the UNBIND accepted", [&back(true)[..], &[*n0, *n1, 0xEB, 0x80, 0x00, 0x32]].concat())),
        // data flow control: no more brackets
        0x40 if ru == [0x70] => out.push(("no more brackets either", request([0x4B, 0x91, 0x00], &[0x70]))),
        // a conversation's data
        0x00 => {
            let attach = rh0 & 0x0A == 0x0A && ru.len() > 10 && ru[1] == 0x05;
            let program = if attach { ru.get(10..10 + usize::from(ru[9])).unwrap_or(&[]) } else { &[] };
            if program == [0x06, 0xF1] {
                let mut reply = ru[usize::from(ru[0]).min(ru.len())..].to_vec();
                if reply.len() > 4 {
                    reply[4] = 0x0A;
                }
                out.push(("the change of the number of sessions agreed to", request([0x03, 0x91, 0x01], &reply)));
                return out;
            }
            if attach {
                *taken = Some(ru[usize::from(ru[0]).min(ru.len())..].to_vec());
            } else if let Some(t) = taken.as_mut() {
                t.extend(ru);
            }
            // the chain's end, a definite response asked: confirmed
            if rh0 & 0x01 != 0 && rh1 & 0x10 == 0 && rh1 & 0xA0 != 0 {
                // a response on a type 6.2 session names the bracket, not the request: the
                // first one the primary began (as the machine's own confirmations read)
                let _ = (n0, n1);
                out.push(("the chain confirmed", [&back(false)[..], &[0x80, 0x00, 0x83, rh1 & 0xA0, 0x00]].concat()));
            }
        }
        _ => {}
    }
    out
}

pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let t: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if t.len() % 2 != 0 {
        return None;
    }
    t.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok()).collect()
}

/// The station's sessions: what it wants, what it is sending, what it is taking.
pub struct Script {
    /// The next BIND's byte 7.
    pub protocols: u8,
    /// The logical units (the station's, the other node's) between which sessions of the blank
    /// mode are wanted.
    pub wanting: Option<(String, String)>,
    /// A chain to send on the blank mode's session.
    pub chain: Option<Chain>,
    /// A chain being taken from the other node, the chains taken, the request numbers.
    received: Option<Vec<u8>>,
    files: u32,
    numbers: std::collections::HashMap<(u8, u8), u16>,
}

impl Default for Script {
    fn default() -> Script {
        Script { protocols: 0x33, wanting: None, chain: None, received: None, files: 0, numbers: Default::default() }
    }
}

impl Script {
    /// The BIND of the service session from `from` to `to`, with `file` (a message unit) to
    /// send once the blank mode has a session; `None` if a name cannot be written.
    pub fn sessions(&mut self, from: &str, to: &str, file: Option<&str>) -> Option<Vec<u8>> {
        let info = bind(from, to, "SNASVCMG", 1, self.protocols)?;
        self.chain = file.and_then(|f| match std::fs::read(f) {
            Ok(data) => Some(Chain { data, at: 0, number: 2, confirmed: false, left: 0, next: None, ending: false }),
            Err(e) => {
                println!("{f}: {e}");
                None
            }
        });
        self.wanting = Some((from.to_string(), to.to_string()));
        Some(info)
    }

    /// A unit taken from the link, the station's name `own`: the units to send, in order.
    pub fn taken(&mut self, info: &[u8], own: &str, say: &dyn Fn(String)) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        // the blank mode's session: a pacing message lets the chain's next units go, the
        // other's confirmation of the chain ends the conversation
        if let (Some(c), [th0, _, 0x02, 0x02, _, _, rh0, rh1, _, ru @ ..]) = (self.chain.as_mut(), info) {
            if th0 & 0x01 != 0 && *rh0 == 0x83 && ru.len() == 3 {
                c.next = Some(usize::from(u16::from_be_bytes([ru[1], ru[2]]) & 0x7FFF));
            } else if rh0 & 0x80 != 0 && rh1 & 0x30 == 0x20 && c.at == c.data.len() && !c.confirmed {
                c.confirmed = true;
                c.ending = true;
                say("the chain is confirmed".into());
            }
            let units = c.more();
            if !units.is_empty() {
                say(format!("to send, {} requests: the chain up to byte {} of {}{}", units.len(), c.at, c.data.len(), if c.confirmed && !c.ending { ", and the conversation's end" } else { "" }));
            }
            out.extend(units);
            // refused: nothing more of the chain is sent
            if rh0 & 0x80 != 0 && rh1 & 0x10 != 0 {
                c.at = c.data.len();
            }
        }
        // the sessions the other node starts are answered whatever the station wants
        let was = self.received.as_ref().map_or(0, Vec::len);
        let ended = info.len() > 8 && info[0] & 0x02 == 0 && info[6] & 0xE1 == 0x01;
        for (what, answer) in in_answer_to_theirs(info, own, &mut self.received, &mut self.numbers) {
            say(format!("to send, {what}: {}", hex(&answer)));
            out.push(answer);
        }
        if let Some(r) = self.received.as_ref().filter(|r| ended || (was == 0 && !r.is_empty())) {
            if ended {
                self.files += 1;
                let file = format!("received-{}.dist", self.files);
                match std::fs::write(&file, r) {
                    Ok(()) => say(format!("a chain of {} bytes is taken: written to {file}", r.len())),
                    Err(e) => say(format!("a chain of {} bytes is taken; {file}: {e}", r.len())),
                }
            } else {
                say("a conversation is attached: its chain is being taken".into());
            }
        }
        if ended {
            self.received = None;
        }
        // pacing is answered on every session; the rest is for the sessions wanted
        let (from, to) = self.wanting.as_ref().map_or(("", ""), |(f, t)| (f.as_str(), t.as_str()));
        for (what, answer) in in_answer(info, from, to, self.protocols) {
            say(format!("to send, {what}: {}", hex(&answer)));
            out.push(answer);
        }
        out
    }
}
