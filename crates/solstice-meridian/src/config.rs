//! Meridian's configuration: the machine lines it carries, from a TOML file or, for one line,
//! from the command line.

use crate::board::SummaryConfig;
use crate::dlsw::{DlswConfig, PORT};
use crate::snusnu::msg::SnaName;
use crate::snusnu::SnusnuConfig;
use crate::wire;
use solstice_formats::toml::{self, Table};
use std::net::{SocketAddr, ToSocketAddrs};

/// The end of the machine's line the converter takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Found from the machine (the default): one that speaks first (an XID or a SNRM of its own)
    /// has a primary's or a negotiable line and the converter is its secondary; one that stays
    /// silent until a LAN station identifies itself has a secondary's line and the converter is
    /// its primary.  A negotiable machine is made the secondary when the far one is the primary,
    /// or negotiable too and this converter's LAN address is the higher.
    Auto,
    /// The converter the secondary: the machine the primary.  The LAN is told the machine's role
    /// as a fixed one, so that a negotiable station there takes the complement.
    Secondary,
    /// The converter the primary: the machine the secondary.
    Primary,
}

impl Role {
    /// The other fixed end of the line (auto stays auto).
    pub fn other(self) -> Role {
        match self {
            Role::Auto => Role::Auto,
            Role::Secondary => Role::Primary,
            Role::Primary => Role::Secondary,
        }
    }
}

impl Role {
    fn parse(text: &str) -> Result<Role, String> {
        match text {
            "auto" => Ok(Role::Auto),
            "secondary" => Ok(Role::Secondary),
            "primary" => Ok(Role::Primary),
            other => Err(format!("role {other:?}: auto, primary or secondary")),
        }
    }
}

/// Where a line's logical link goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lan {
    /// An Ethernet: the host's TAP interface (it exists already).
    Tap(String),
    /// Another data link switch, through the process's `[dlsw]`.
    Dlsw,
    /// A circuit through the process's `[snusnu]` concentrator to the route named `target`,
    /// the machine published as its control point `cp` and its LU `lu`.
    Snusnu {
        target: SnaName,
        cp: SnaName,
        lu: SnaName,
    },
}

/// One machine line and the LAN station it is carried to.
#[derive(Clone, Debug, PartialEq)]
pub struct LineConfig {
    /// The line's name in the log, when there is more than one.
    pub name: Option<String>,
    /// The machine's line: `udp ADDRESS:PORT [PEER:PORT]` or `udp fd:N [PEER:PORT]` (the serial
    /// pseudowire over UDP, the ends peers).
    pub machine: String,
    /// The station address the machine polls.
    pub station: u8,
    pub lan: Lan,
    /// The converter's own address on the LAN, and the other station's.
    pub own: [u8; 6],
    pub other: [u8; 6],
    pub role: Role,
    /// The status screen's file, and the commands file.
    pub status: Option<String>,
    pub commands: Option<String>,
}

pub const USAGE: &str = "usage: meridian CONFIG.toml\n       meridian \"udp ADDRESS:PORT|fd:N [PEER:PORT]\" STATION TAP OWN-ADDRESS OTHER-ADDRESS [--role auto|primary|secondary] [--status FILE] [--commands FILE]";

/// A configuration file: the switch, if any line goes over DLSw, and the lines.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub dlsw: Option<DlswConfig>,
    pub snusnu: Option<SnusnuConfig>,
    pub lines: Vec<LineConfig>,
    pub lans: Vec<LanConfig>,
    /// Where the summary of every line goes ([`crate::board`]).
    pub summary: SummaryConfig,
}

/// A LAN side of the switch: an Ethernet whose stations reach far stations through DLSw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanConfig {
    pub name: String,
    /// The host's TAP interface (it exists already).
    pub tap: String,
    /// The stations on the Ethernet, and the far stations the switch stands for there.
    pub stations: Vec<[u8; 6]>,
    pub remotes: Vec<[u8; 6]>,
}

/// A configuration file: one `[[line]]` table each line, and a `[dlsw]` table when a line is
/// carried to another data link switch (`dlsw = true` in place of `tap`).
///
/// ```toml
/// [dlsw]
/// listen = "0.0.0.0:2065"       # optional: where other switches dial this one
/// peers = ["192.0.2.7"]         # optional: switches this one dials (port 2065 if not given)
/// window = 20                   # optional: the pacing window granted each circuit
///
/// [[lan]]                       # a LAN side: its stations reach far ones through DLSw
/// name = "v4"
/// tap = "merlan"
/// stations = ["02:00:00:00:0b:20"]   # on this Ethernet
/// remotes = ["02:00:00:00:0b:10"]    # far stations, answered for here
///
/// [[line]]
/// name = "b10"                  # optional: the log's prefix
/// machine = "udp 127.0.0.1:24002 127.0.0.1:24001"   # or "udp fd:3 127.0.0.1:24001"
/// station = "01"
/// tap = "mer0"                  # or: dlsw = true
/// own = "02:00:00:00:0b:10"
/// other = "02:00:00:00:0b:20"
/// role = "auto"                 # auto (the default), primary or secondary
/// status = "b10.status"         # optional
/// commands = "b10.cmd"          # optional
/// ```
///
/// A line carried straight to a snusnu concentrator names the route it reaches in place of
/// `tap`, and the machine's control point (and LU, if not the CP's name); `own` and `other`
/// are then optional:
///
/// ```toml
/// [snusnu]
/// url = "ws://127.0.0.1:8765/router/v1/ws"   # a local TLS tunnel to the concentrator
/// host = "concentrator.example.net"             # optional: the Host header
/// token_file = "snusnu.token"                 # the router credential (or token = "...")
///
/// [[line]]
/// machine = "udp 127.0.0.1:24002 127.0.0.1:24001"
/// station = "01"
/// snusnu = "SNUSNU.SVC"
/// cp = "NETA.B10"
/// lu = "NETA.B10"        # optional
/// ```
///
/// The machine's CP and LU are published as this router's routes, so other routers can start
/// sessions toward the machine too: each comes as a circuit of its own and shares the line's
/// link to the machine with the line's own circuit (nothing more to configure).
///
/// Meridian speaks plain `ws://`; a concentrator served as `wss://` is dialled through a local
/// TLS tunnel, for example
/// `socat TCP-LISTEN:8765,bind=127.0.0.1,reuseaddr,fork OPENSSL:HOST:443,verify=1,snihost=HOST`,
/// with `host = "HOST"` so the request names the concentrator.
pub fn from_toml(text: &str) -> Result<Config, String> {
    let doc = toml::parse(text).map_err(|e| e.to_string())?;
    from_table(&doc, &Machines::Udp)
}

/// What a line's `machine` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Machines {
    /// The program's: the serial pseudowire over UDP, `udp ADDRESS:PORT [PEER:PORT]` or
    /// `udp fd:N [PEER:PORT]`.
    Udp,
    /// A machine's own lines, in its run: one of these names (`mfiop`, a System/38 line's
    /// transmit OU).  A line without a `name` is named after its machine (and its station, on a
    /// multipoint line).
    Named(Vec<String>),
}

/// A configuration as [`from_toml`] reads one, from its table: the file's, or a machine's
/// `[meridian]`, its lines' `machine` naming `machines`.
pub fn from_table(doc: &Table, machines: &Machines) -> Result<Config, String> {
    for key in doc.keys() {
        if !["line", "dlsw", "lan", "snusnu", "summary"].contains(&key) {
            return Err(format!(
                "{key}: not a Meridian setting (line, lan, dlsw, snusnu, summary)"
            ));
        }
    }
    let dlsw = doc
        .get("dlsw")
        .map(|v| {
            v.as_table()
                .ok_or("dlsw: a table".to_string())
                .and_then(switch)
        })
        .transpose()
        .map_err(|e| format!("dlsw: {e}"))?;
    let snusnu = doc
        .get("snusnu")
        .map(|v| {
            v.as_table()
                .ok_or("snusnu: a table".to_string())
                .and_then(concentrator)
        })
        .transpose()
        .map_err(|e| format!("snusnu: {e}"))?;
    let summary = doc
        .get("summary")
        .map(|v| {
            v.as_table()
                .ok_or("summary: a table".to_string())
                .and_then(summary)
        })
        .transpose()
        .map_err(|e| format!("summary: {e}"))?
        .unwrap_or_default();
    let mut lans = Vec::new();
    for (i, v) in doc
        .get("lan")
        .and_then(|v| v.as_array())
        .unwrap_or(&[])
        .iter()
        .enumerate()
    {
        let t = v
            .as_table()
            .ok_or_else(|| format!("lan {}: not a table", i + 1))?;
        lans.push(lan(t).map_err(|e| format!("lan {}: {e}", i + 1))?);
    }
    if !lans.is_empty() && dlsw.is_none() {
        return Err("a [[lan]] needs a [dlsw] table".into());
    }
    let lines = match doc.get("line") {
        Some(v) => v.as_array().ok_or("line: [[line]] tables")?,
        None if !lans.is_empty() => &[],
        None => return Err("no [[line]]".into()),
    };
    let mut out = Vec::new();
    for (i, v) in lines.iter().enumerate() {
        let t = v
            .as_table()
            .ok_or_else(|| format!("line {}: not a table", i + 1))?;
        out.push(line(t, machines).map_err(|e| format!("line {}: {e}", i + 1))?);
    }
    if let Machines::Named(_) = machines {
        for i in 0..out.len() {
            if out[i].name.is_none() {
                let shared = out.iter().filter(|l| l.machine == out[i].machine).count() > 1;
                out[i].name = Some(if shared {
                    format!("{}.{:02x}", out[i].machine, out[i].station)
                } else {
                    out[i].machine.clone()
                });
            }
        }
    }
    let named = out.iter().filter(|l| l.name.is_some()).count();
    if out.len() > 1 && named != out.len() {
        return Err("more than one line: each needs a name".into());
    }
    multipoint(&mut out)?;
    if dlsw.is_none() && out.iter().any(|l| l.lan == Lan::Dlsw) {
        return Err("a line with dlsw = true needs a [dlsw] table".into());
    }
    if snusnu.is_none() && out.iter().any(|l| matches!(l.lan, Lan::Snusnu { .. })) {
        return Err("a line with snusnu = \"NETID.NAME\" needs a [snusnu] table".into());
    }
    Ok(Config {
        dlsw,
        snusnu,
        lines: out,
        lans,
        summary,
    })
}

/// The `[summary]` table: its files, and the address its page is served on (an address with a
/// port; a name is looked up).
fn summary(t: &Table) -> Result<SummaryConfig, String> {
    const KEYS: [&str; 3] = ["file", "json", "http"];
    if let Some(k) = t.keys().find(|k| !KEYS.contains(k)) {
        return Err(format!("{k}: not a summary setting ({})", KEYS.join(", ")));
    }
    let text = |k: &str| {
        t.get(k)
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{k}: a string"))
            })
            .transpose()
    };
    let http = text("http")?
        .map(|a| {
            a.to_socket_addrs()
                .ok()
                .and_then(|mut i| i.next())
                .ok_or_else(|| format!("http: {a:?} is not ADDRESS:PORT"))
        })
        .transpose()?;
    Ok(SummaryConfig {
        file: text("file")?,
        json: text("json")?,
        http,
    })
}

fn lan(t: &Table) -> Result<LanConfig, String> {
    const KEYS: [&str; 4] = ["name", "tap", "stations", "remotes"];
    if let Some(k) = t.keys().find(|k| !KEYS.contains(k)) {
        return Err(format!("{k}: not a lan setting ({})", KEYS.join(", ")));
    }
    let text = |k: &str| {
        t.get(k)
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .ok_or_else(|| format!("{k}: a string"))
    };
    let macs = |k: &str| -> Result<Vec<[u8; 6]>, String> {
        let list = t
            .get(k)
            .and_then(|v| v.as_array())
            .ok_or_else(|| format!("{k}: a list of addresses"))?;
        let out = list
            .iter()
            .map(|v| {
                v.as_str()
                    .and_then(wire::mac)
                    .ok_or_else(|| format!("{k}: {v:?} is not an address"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if out.is_empty() {
            return Err(format!("{k}: empty"));
        }
        Ok(out)
    };
    Ok(LanConfig {
        name: text("name")?,
        tap: text("tap")?,
        stations: macs("stations")?,
        remotes: macs("remotes")?,
    })
}

/// An address and port, the port [`PORT`] if not given; a name is looked up.  An IPv6
/// address takes a port only in brackets (`[2001:db8::7]:2067`); bare, it is all address.
fn address(text: &str) -> Result<SocketAddr, String> {
    if let Ok(ip) = text.parse::<std::net::IpAddr>() {
        return Ok(SocketAddr::new(ip, PORT));
    }
    let with_port = if text.parse::<SocketAddr>().is_ok()
        || text
            .rsplit_once(':')
            .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
    {
        text.to_string()
    } else {
        format!("{text}:{PORT}")
    };
    with_port
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.next())
        .ok_or_else(|| format!("{text:?}: not an address"))
}

/// Lines that name the same `machine` are the stations of one multipoint line: each at its own
/// address, each a secondary (the machine polls them).  A role not given is the secondary's.
fn multipoint(lines: &mut [LineConfig]) -> Result<(), String> {
    for i in 0..lines.len() {
        let shared: Vec<usize> = (0..lines.len())
            .filter(|&j| lines[j].machine == lines[i].machine)
            .collect();
        if shared.len() < 2 {
            continue;
        }
        for &j in &shared {
            if j != i && lines[j].station == lines[i].station {
                return Err(format!(
                    "lines {} and {} are both station {:02x} of the same machine line",
                    i + 1,
                    j + 1,
                    lines[i].station
                ));
            }
        }
        match lines[i].role {
            Role::Primary => {
                return Err(format!(
                    "line {}: a station of a multipoint line is a secondary (the machine polls it), not role = \"primary\"",
                    i + 1
                ))
            }
            _ => lines[i].role = Role::Secondary,
        }
    }
    Ok(())
}

fn concentrator(t: &Table) -> Result<SnusnuConfig, String> {
    const KEYS: [&str; 5] = ["url", "host", "token", "token_file", "insecure"];
    if let Some(k) = t.keys().find(|k| !KEYS.contains(k)) {
        return Err(format!("{k}: not a snusnu setting ({})", KEYS.join(", ")));
    }
    let text = |k: &str| {
        t.get(k)
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{k}: a string"))
            })
            .transpose()
    };
    // a token_file is read when Meridian starts (SnusnuConfig::read_token)
    let (token, token_file) = match (text("token")?, text("token_file")?) {
        (Some(t), None) => {
            crate::snusnu::check_token(&t)?;
            (t, None)
        }
        (None, Some(f)) => (String::new(), Some(f)),
        _ => return Err("token or token_file: one of them".into()),
    };
    let insecure = match t.get("insecure") {
        None => false,
        Some(v) => v.as_bool().ok_or("insecure: true or false")?,
    };
    let url = text("url")?.ok_or("url: missing")?;
    let mut c = SnusnuConfig::from_url_allowing(&url, text("host")?, token, insecure)?;
    c.token_file = token_file;
    Ok(c)
}

fn switch(t: &Table) -> Result<DlswConfig, String> {
    const KEYS: [&str; 3] = ["listen", "peers", "window"];
    if let Some(k) = t.keys().find(|k| !KEYS.contains(k)) {
        return Err(format!("{k}: not a dlsw setting ({})", KEYS.join(", ")));
    }
    let mut cfg = DlswConfig::default();
    if let Some(v) = t.get("listen") {
        cfg.listen = Some(address(v.as_str().ok_or("listen: a string")?)?);
    }
    if let Some(v) = t.get("peers") {
        for p in v.as_array().ok_or("peers: a list of addresses")? {
            cfg.peers
                .push(address(p.as_str().ok_or("peers: a list of addresses")?)?);
        }
    }
    if let Some(v) = t.get("window") {
        cfg.window = v
            .as_integer()
            .and_then(|w| u16::try_from(w).ok())
            .filter(|&w| w > 0)
            .ok_or("window: a number 1-65535")?;
    }
    if cfg.listen.is_none() && cfg.peers.is_empty() {
        return Err("neither listen nor peers: no other switch can be reached".into());
    }
    Ok(cfg)
}

fn line(t: &Table, machines: &Machines) -> Result<LineConfig, String> {
    const KEYS: [&str; 13] = [
        "name", "machine", "station", "tap", "dlsw", "own", "other", "role", "status", "commands",
        "snusnu", "cp", "lu",
    ];
    if let Some(k) = t.keys().find(|k| !KEYS.contains(k)) {
        return Err(format!("{k}: not a line setting ({})", KEYS.join(", ")));
    }
    let text = |k: &str| {
        t.get(k)
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{k}: a string"))
            })
            .transpose()
    };
    let need = |k: &str| text(k)?.ok_or_else(|| format!("{k}: missing"));
    let mac = |k: &str| {
        need(k).and_then(|s| wire::mac(&s).ok_or_else(|| format!("{k} {s:?}: not an address")))
    };
    let station = need("station")?;
    let dlsw = t
        .get("dlsw")
        .map(|v| v.as_bool().ok_or("dlsw: true or false"))
        .transpose()?
        .unwrap_or(false);
    let name = |k: &str| -> Result<Option<SnaName>, String> {
        text(k)?
            .map(|s| SnaName::parse(&s).ok_or_else(|| format!("{k} {s:?}: not NETID.NAME")))
            .transpose()
    };
    let lan = match (text("tap")?, dlsw, name("snusnu")?) {
        (Some(tap), false, None) => Lan::Tap(tap),
        (None, true, None) => Lan::Dlsw,
        (None, false, Some(target)) => {
            let cp = name("cp")?.ok_or("cp: missing (the machine's control point, NETID.NAME)")?;
            let lu = name("lu")?.unwrap_or_else(|| cp.clone());
            Lan::Snusnu { target, cp, lu }
        }
        (None, false, None) => return Err("tap: missing (or dlsw = true, or snusnu)".into()),
        _ => return Err("tap, dlsw = true and snusnu: only one of them".into()),
    };
    let snusnu = matches!(lan, Lan::Snusnu { .. });
    if !snusnu && (t.get("cp").is_some() || t.get("lu").is_some()) {
        return Err("cp and lu are for a line with snusnu".into());
    }
    // a snusnu line's addresses are only between the converter and its port
    let mac = |k: &str, default: [u8; 6]| {
        if snusnu && t.get(k).is_none() {
            Ok(default)
        } else {
            mac(k)
        }
    };
    Ok(LineConfig {
        name: text("name")?,
        machine: machine_line(need("machine")?, machines)?,
        station: u8::from_str_radix(&station, 16)
            .map_err(|_| format!("station {station:?}: a hexadecimal byte"))?,
        lan,
        own: mac("own", [2, 0, 0, 0, 0, 1])?,
        other: mac("other", [2, 0x53, 0x4E, 0xFF, 0xFF, 0xFF])?,
        role: text("role")?.map_or(Ok(Role::Auto), |r| Role::parse(&r))?,
        status: text("status")?,
        commands: text("commands")?,
    })
}

/// One line from the command line.
/// The machine's line as spelled, if it is spelled as one: `udp ADDRESS:PORT [PEER:PORT]` or
/// `udp fd:N [PEER:PORT]` (the line is opened when its converter starts).  The TCP forms are gone.
fn machine_line(spec: String, machines: &Machines) -> Result<String, String> {
    if let Machines::Named(names) = machines {
        return if names.contains(&spec) {
            Ok(spec)
        } else {
            Err(format!(
                "machine {spec:?}: not one of this machine's lines set to \"meridian\" ({})",
                if names.is_empty() { "none".to_string() } else { names.join(", ") }
            ))
        };
    }
    let words: Vec<&str> = spec.split_whitespace().collect();
    let addr = |a: &str| a.parse::<std::net::SocketAddr>().is_ok();
    let fd = |a: &str| {
        a.strip_prefix("fd:")
            .is_some_and(|n| n.parse::<i32>().is_ok())
    };
    match words.as_slice() {
        ["udp", a, rest @ ..] if rest.len() <= 1 && (addr(a) || fd(a)) && rest.iter().all(|p| addr(p)) => Ok(spec),
        _ => Err(format!(
            "machine {spec:?}: \"udp ADDRESS:PORT [PEER:PORT]\" or \"udp fd:N [PEER:PORT]\" (the machine's line is a serial pseudowire over UDP)"
        )),
    }
}

pub fn from_args(mut args: Vec<String>) -> Result<LineConfig, String> {
    let mut option = |name: &str| -> Option<String> {
        let i = args.iter().position(|a| a == name)?;
        args.remove(i);
        (i < args.len()).then(|| args.remove(i))
    };
    let status = option("--status");
    let commands = option("--commands");
    let role = option("--role").map_or(Ok(Role::Auto), |r| Role::parse(&r))?;
    let [machine, station, tap, own, other]: [String; 5] =
        args.try_into().map_err(|_| USAGE.to_string())?;
    Ok(LineConfig {
        name: None,
        machine: machine_line(machine, &Machines::Udp)?,
        station: u8::from_str_radix(&station, 16).map_err(|_| USAGE.to_string())?,
        lan: Lan::Tap(tap),
        own: wire::mac(&own).ok_or(USAGE)?,
        other: wire::mac(&other).ok_or(USAGE)?,
        role,
        status,
        commands,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = "[[line]]\nmachine = \"udp 127.0.0.1:24002 127.0.0.1:24001\"\nstation = \"01\"\ntap = \"mer0\"\nown = \"02:00:00:00:0b:10\"\nother = \"02:00:00:00:0b:20\"\nrole = \"primary\"\n";

    #[test]
    fn a_line_from_a_file() {
        let lines = from_toml(ONE).unwrap().lines;
        assert_eq!(lines.len(), 1);
        let l = &lines[0];
        assert_eq!(
            (l.machine.as_str(), l.station, l.lan.clone(), l.role),
            (
                "udp 127.0.0.1:24002 127.0.0.1:24001",
                1,
                Lan::Tap("mer0".into()),
                Role::Primary
            )
        );
        assert_eq!(l.own, [2, 0, 0, 0, 0x0b, 0x10]);
        assert_eq!((l.name.clone(), l.status.clone()), (None, None));
    }

    #[test]
    fn the_command_line_says_the_same() {
        let args = |first: &str| {
            std::iter::once(first)
                .chain("01 mer0 02:00:00:00:0b:10 02:00:00:00:0b:20 --role primary".split(' '))
                .map(String::from)
                .collect()
        };
        assert_eq!(
            from_args(args("udp 127.0.0.1:24002 127.0.0.1:24001")).unwrap(),
            from_toml(ONE).unwrap().lines[0]
        );
        // the TCP forms are refused, by the file too
        for gone in ["127.0.0.1:23711", "fd:3"] {
            assert!(
                from_args(args(gone))
                    .unwrap_err()
                    .contains("serial pseudowire over UDP"),
                "{gone}"
            );
            assert!(
                from_toml(&ONE.replace("udp 127.0.0.1:24002 127.0.0.1:24001", gone)).is_err(),
                "{gone}"
            );
        }
        assert!(from_args(args("udp fd:3")).is_ok() && from_args(args("udp fd:x")).is_err());
    }

    #[test]
    fn two_lines_need_names() {
        let two = format!("{ONE}{ONE}");
        assert!(from_toml(&two).unwrap_err().contains("each needs a name"));
        let named = format!(
            "{}{}",
            ONE.replace("[[line]]\n", "[[line]]\nname = \"a\"\n"),
            ONE.replace("[[line]]\n", "[[line]]\nname = \"b\"\n")
                .replace("24002 127.0.0.1:24001", "24004 127.0.0.1:24003")
        );
        assert_eq!(from_toml(&named).unwrap().lines.len(), 2);
    }

    #[test]
    fn mistakes_are_named() {
        assert!(
            from_toml(&ONE.replace("role = \"primary\"", "role = \"boss\""))
                .unwrap_err()
                .contains("auto, primary or secondary")
        );
        assert_eq!(
            from_toml(&ONE.replace("role = \"primary\"\n", ""))
                .unwrap()
                .lines[0]
                .role,
            Role::Auto
        );
        assert!(from_toml(&ONE.replace("tap =", "tapp ="))
            .unwrap_err()
            .contains("tapp: not a line setting"));
        assert!(
            from_toml(&ONE.replace("station = \"01\"", "station = \"zz\""))
                .unwrap_err()
                .contains("hexadecimal")
        );
        assert!(from_toml("[bridge]\n")
            .unwrap_err()
            .contains("not a Meridian setting"));
    }

    #[test]
    fn a_line_over_dlsw() {
        let one = ONE.replace("tap = \"mer0\"", "dlsw = true");
        assert!(from_toml(&one)
            .unwrap_err()
            .contains("needs a [dlsw] table"));
        let cfg = from_toml(&format!("[dlsw]\nlisten = \"0.0.0.0\"\npeers = [\"192.0.2.7\", \"192.0.2.8:2067\"]\nwindow = 7\n{one}")).unwrap();
        let d = cfg.dlsw.unwrap();
        assert_eq!(d.listen, Some("0.0.0.0:2065".parse().unwrap()));
        assert_eq!(
            d.peers,
            [
                "192.0.2.7:2065".parse().unwrap(),
                "192.0.2.8:2067".parse().unwrap()
            ]
        );
        assert_eq!((d.window, cfg.lines[0].lan.clone()), (7, Lan::Dlsw));
        assert!(from_toml(&format!("[dlsw]\nwindow = 7\n{one}"))
            .unwrap_err()
            .contains("neither listen nor peers"));
        assert!(
            from_toml(&one.replace("dlsw = true", "dlsw = true\ntap = \"x\""))
                .unwrap_err()
                .contains("only one of them")
        );
    }

    #[test]
    fn a_summary_table_names_its_files_and_the_page_address() {
        let one = "[[line]]\nmachine = \"udp 127.0.0.1:24002\"\nstation = \"01\"\ntap = \"t\"\nown = \"02:00:00:00:0b:10\"\nother = \"02:00:00:00:0b:20\"\n";
        assert_eq!(from_toml(one).unwrap().summary, SummaryConfig::default());
        let cfg = from_toml(&format!(
            "[summary]\nfile = \"m.status\"\njson = \"m.json\"\nhttp = \"127.0.0.1:8065\"\n{one}"
        ))
        .unwrap();
        assert_eq!(
            cfg.summary,
            SummaryConfig {
                file: Some("m.status".into()),
                json: Some("m.json".into()),
                http: Some("127.0.0.1:8065".parse().unwrap()),
            }
        );
        assert!(
            from_toml(&format!("[summary]\nhttp = \"127.0.0.1\"\n{one}"))
                .unwrap_err()
                .contains("not ADDRESS:PORT")
        );
        assert!(from_toml(&format!("[summary]\nport = 1\n{one}"))
            .unwrap_err()
            .contains("not a summary setting"));
    }

    #[test]
    fn lines_on_one_machine_line_are_the_stations_of_a_multipoint_line() {
        let station = |name: &str, address: &str, tap: &str| {
            format!("[[line]]\nname = \"{name}\"\nmachine = \"udp 127.0.0.1:24002 127.0.0.1:24001\"\nstation = \"{address}\"\ntap = \"{tap}\"\nown = \"02:00:00:00:0b:10\"\nother = \"02:00:00:00:0b:20\"\n")
        };
        let two = format!("{}{}", station("a", "01", "t1"), station("b", "02", "t2"));
        let cfg = from_toml(&two).unwrap();
        assert_eq!(
            cfg.lines
                .iter()
                .map(|l| (l.station, l.role))
                .collect::<Vec<_>>(),
            [(1, Role::Secondary), (2, Role::Secondary)]
        );
        let clash = format!("{}{}", station("a", "01", "t1"), station("b", "01", "t2"));
        assert!(from_toml(&clash).unwrap_err().contains("both station 01"));
        let primary = format!(
            "{}role = \"primary\"\n{}",
            station("a", "01", "t1"),
            station("b", "02", "t2")
        );
        assert!(from_toml(&primary).unwrap_err().contains("is a secondary"));
        // a line alone keeps auto
        assert_eq!(
            from_toml(&station("a", "01", "t1")).unwrap().lines[0].role,
            Role::Auto
        );
    }

    #[test]
    fn a_line_to_a_snusnu_concentrator() {
        let line = "[[line]]\nmachine = \"udp 127.0.0.1:24002 127.0.0.1:24001\"\nstation = \"01\"\nsnusnu = \"SNUSNU.SVC\"\ncp = \"NETA.B10\"\n";
        let table = "[snusnu]\nurl = \"ws://127.0.0.1:8765\"\nhost = \"concentrator.example.net\"\ntoken = \"abc\"\n";
        let cfg = from_toml(&format!("{table}{line}")).unwrap();
        let s = cfg.snusnu.unwrap();
        assert_eq!(
            (s.address.as_str(), s.path.as_str(), s.token.as_str()),
            ("127.0.0.1:8765", "/router/v1/ws", "abc")
        );
        let l = &cfg.lines[0];
        let n = |s: &str| SnaName::parse(s).unwrap();
        assert_eq!(
            l.lan,
            Lan::Snusnu {
                target: n("SNUSNU.SVC"),
                cp: n("NETA.B10"),
                lu: n("NETA.B10")
            }
        );
        assert_eq!(l.other, [2, 0x53, 0x4E, 0xFF, 0xFF, 0xFF]);
        assert!(from_toml(line)
            .unwrap_err()
            .contains("needs a [snusnu] table"));
        assert!(
            from_toml(&format!("{table}{}", line.replace("cp = ", "lu = ")))
                .unwrap_err()
                .contains("cp: missing")
        );
        assert!(from_toml(&format!("{table}{line}tap = \"x\"\n"))
            .unwrap_err()
            .contains("only one of them"));
        assert!(
            from_toml(&format!("{}{line}", table.replace("token", "tokn")))
                .unwrap_err()
                .contains("tokn: not a snusnu setting")
        );
        // a token_file is read when Meridian starts: missing, the configuration still loads
        let filed = table.replace("token = \"abc\"", "token_file = \"/no/such/meridian.token\"");
        let mut s = from_toml(&format!("{filed}{line}")).unwrap().snusnu.unwrap();
        assert_eq!(s.token_file.as_deref(), Some("/no/such/meridian.token"));
        assert!(s.read_token().unwrap_err().contains("token_file /no/such/meridian.token"));
        // a plain ws:// to another host: refused with TLS built in, unless insecure = true
        let far = table.replace("127.0.0.1", "192.0.2.7");
        if crate::snusnu::TLS {
            assert!(from_toml(&format!("{far}{line}")).unwrap_err().contains("insecure = true"));
        }
        let open = from_toml(&format!("{far}insecure = true\n{line}")).unwrap().snusnu.unwrap();
        assert_eq!((open.address.as_str(), open.tls.as_deref()), ("192.0.2.7:8765", None));
        assert!(from_toml(&format!("{far}insecure = \"yes\"\n{line}"))
            .unwrap_err()
            .contains("insecure: true or false"));
        let wss = from_toml(&format!("{}{line}", table.replace("ws://", "wss://")));
        if crate::snusnu::TLS {
            // dialled by its address, checked by the name the Host header gives
            let c = wss.unwrap().snusnu.unwrap();
            assert_eq!(c.tls.as_deref(), Some("concentrator.example.net"));
        } else {
            assert!(wss.unwrap_err().contains("TLS tunnel"));
        }
        assert!(from_toml(&format!("{ONE}cp = \"A.B\"\n"))
            .unwrap_err()
            .contains("cp and lu are for"));
    }

    #[test]
    fn a_lan_side_alone() {
        let lan = "[dlsw]\nlisten = \"127.0.0.2\"\n[[lan]]\nname = \"v4\"\ntap = \"merlan\"\nstations = [\"02:00:00:00:0b:20\"]\nremotes = [\"02:00:00:00:0b:10\"]\n";
        let cfg = from_toml(lan).unwrap();
        assert!(cfg.lines.is_empty());
        assert_eq!(
            cfg.lans,
            [LanConfig {
                name: "v4".into(),
                tap: "merlan".into(),
                stations: vec![[2, 0, 0, 0, 0x0b, 0x20]],
                remotes: vec![[2, 0, 0, 0, 0x0b, 0x10]]
            }]
        );
        assert!(
            from_toml(&lan.replace("[dlsw]\nlisten = \"127.0.0.2\"\n", ""))
                .unwrap_err()
                .contains("needs a [dlsw]")
        );
        assert!(
            from_toml(&lan.replace("remotes = [\"02:00:00:00:0b:10\"]", "remotes = []"))
                .unwrap_err()
                .contains("remotes: empty")
        );
    }

    #[test]
    fn a_bare_ipv6_peer_is_an_address_with_the_dlsw_port() {
        assert_eq!(
            address("2001:db8::7").unwrap(),
            "[2001:db8::7]:2065".parse().unwrap()
        );
        assert_eq!(
            address("[2001:db8::7]:2067").unwrap(),
            "[2001:db8::7]:2067".parse().unwrap()
        );
        assert_eq!(
            address("192.0.2.7").unwrap(),
            "192.0.2.7:2065".parse().unwrap()
        );
    }
}
