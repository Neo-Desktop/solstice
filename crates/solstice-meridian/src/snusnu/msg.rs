//! The concentrator's messages this client sends and reads: one `WsEnvelope` per binary
//! WebSocket message (snusnu's `snusnu_ws_v1.proto` and `snusnu_routes_v1.proto`, package
//! `snusnu.control.v1`).

use super::pb::{self, Value, Writer};

/// A network-qualified SNA name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SnaName {
    pub netid: String,
    pub name: String,
}

impl SnaName {
    /// `NETID.NAME`, each 1-8 characters.
    pub fn parse(text: &str) -> Option<SnaName> {
        let (netid, name) = text.split_once('.')?;
        let ok = |s: &str| {
            (1..=8).contains(&s.len())
                && s.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || "$#@".contains(c))
        };
        (ok(netid) && ok(name)).then(|| SnaName {
            netid: netid.into(),
            name: name.into(),
        })
    }

    fn write(&self) -> Writer {
        Writer::new().text(1, &self.netid).text(2, &self.name)
    }

    fn read(b: &[u8]) -> Option<SnaName> {
        let f = pb::fields(b)?;
        Some(SnaName {
            netid: pb::get(&f, 1)?.text(),
            name: pb::get(&f, 2)?.text(),
        })
    }
}

impl std::fmt::Display for SnaName {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}.{}", self.netid, self.name)
    }
}

/// `LU_TYPE_6_2`.
pub const LU_6_2: u64 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resource {
    ControlPoint(SnaName),
    LogicalUnit { lu: SnaName, hosting_cp: SnaName },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub id: u64,
    pub generation: u64,
    pub resource: Resource,
}

impl Route {
    fn write(&self) -> Writer {
        let w = Writer::new().uint(1, self.id).uint(2, self.generation);
        match &self.resource {
            Resource::ControlPoint(cp) => w.message(3, cp.write()),
            Resource::LogicalUnit { lu, hosting_cp } => w.message(
                4,
                Writer::new()
                    .message(1, lu.write())
                    .message(2, hosting_cp.write())
                    // repeated enum, packed
                    .bytes(3, &[LU_6_2 as u8]),
            ),
        }
    }

    fn read(b: &[u8]) -> Option<Route> {
        let f = pb::fields(b)?;
        let resource = if let Some(cp) = pb::get(&f, 3) {
            Resource::ControlPoint(SnaName::read(cp.bytes())?)
        } else {
            let lu = pb::fields(pb::get(&f, 4)?.bytes())?;
            Resource::LogicalUnit {
                lu: SnaName::read(pb::get(&lu, 1)?.bytes())?,
                hosting_cp: SnaName::read(pb::get(&lu, 2)?.bytes())?,
            }
        };
        Some(Route {
            id: pb::get(&f, 1).map_or(0, Value::int),
            generation: pb::get(&f, 2).map_or(0, Value::int),
            resource,
        })
    }
}

/// A route as an open names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteRef {
    pub router_id: Vec<u8>,
    pub epoch: Vec<u8>,
    pub route_id: u64,
    pub generation: u64,
}

impl RouteRef {
    fn write(&self) -> Writer {
        Writer::new()
            .bytes(1, &self.router_id)
            .bytes(2, &self.epoch)
            .uint(3, self.route_id)
            .uint(4, self.generation)
    }

    fn read(b: &[u8]) -> Option<RouteRef> {
        let f = pb::fields(b)?;
        Some(RouteRef {
            router_id: pb::get(&f, 1).map_or(&[][..], Value::bytes).to_vec(),
            epoch: pb::get(&f, 2).map_or(&[][..], Value::bytes).to_vec(),
            route_id: pb::get(&f, 3).map_or(0, Value::int),
            generation: pb::get(&f, 4).map_or(0, Value::int),
        })
    }
}

/// What a circuit carries in the native DLC/PIU profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// An XID (`xid`) or TEST, command or response, with its poll/final bit.
    Type1 {
        xid: bool,
        response: bool,
        poll: bool,
        info: Vec<u8>,
    },
    LinkReady,
    /// An LLC2 I-field's information.
    Information(Vec<u8>),
    /// The session profile's event: one unit of the circuit's one LU-LU session.
    Session(SessionEvent),
    /// A kind this client does not know.
    Other,
}

/// What a circuit carries in the session profile (`CIRCUIT_PROFILE_SESSION_V1`): one LU-LU
/// session, each unit reduced to its sequence number (2 bytes), its RH (3) and its RU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    BindRequest(Vec<u8>),
    /// The BIND's response; `accepted` unless it is a negative one.
    BindResult {
        accepted: bool,
        unit: Vec<u8>,
    },
    /// Any other unit, on its flow.
    Information {
        expedited: bool,
        unit: Vec<u8>,
    },
    /// So many isolated pacing responses (never a window size).
    PacingCredit {
        normal: u64,
        expedited: u64,
    },
    /// UNBIND, the request or its response.
    Unbind(Vec<u8>),
    /// A kind this client does not know.
    Other,
}

impl SessionEvent {
    /// The bytes the event counts against the circuit's credit: its unit's; a pacing credit is
    /// not counted.
    pub fn charged(&self) -> u64 {
        match self {
            SessionEvent::BindRequest(u)
            | SessionEvent::Unbind(u)
            | SessionEvent::BindResult { unit: u, .. }
            | SessionEvent::Information { unit: u, .. } => u.len() as u64,
            SessionEvent::PacingCredit { .. } | SessionEvent::Other => 0,
        }
    }

    fn write(&self) -> Writer {
        match self {
            SessionEvent::BindRequest(u) => Writer::new().bytes_always(1, u),
            SessionEvent::BindResult { accepted, unit } => {
                Writer::new().message(2, Writer::new().bool(1, *accepted).bytes(2, unit))
            }
            SessionEvent::Information { expedited, unit } => {
                Writer::new().message(3, Writer::new().bool(1, *expedited).bytes(2, unit))
            }
            SessionEvent::PacingCredit { normal, expedited } => {
                Writer::new().message(4, Writer::new().uint(1, *normal).uint(2, *expedited))
            }
            SessionEvent::Unbind(u) => Writer::new().bytes_always(5, u),
            SessionEvent::Other => Writer::new(),
        }
    }

    fn read(b: &[u8]) -> Option<SessionEvent> {
        let f = pb::fields(b)?;
        Some(match f.iter().rev().find(|(n, _)| (1..=5).contains(n)) {
            Some(&(1, u)) => SessionEvent::BindRequest(u.bytes().to_vec()),
            Some(&(2, r)) => {
                let r = pb::fields(r.bytes())?;
                SessionEvent::BindResult {
                    accepted: int_of(&r, 1) != 0,
                    unit: bytes_of(&r, 2),
                }
            }
            Some(&(3, i)) => {
                let i = pb::fields(i.bytes())?;
                SessionEvent::Information {
                    expedited: int_of(&i, 1) != 0,
                    unit: bytes_of(&i, 2),
                }
            }
            Some(&(4, c)) => {
                let c = pb::fields(c.bytes())?;
                SessionEvent::PacingCredit {
                    normal: int_of(&c, 1),
                    expedited: int_of(&c, 2),
                }
            }
            Some(&(5, u)) => SessionEvent::Unbind(u.bytes().to_vec()),
            _ => SessionEvent::Other,
        })
    }
}

/// The SNA SAP, as the native profile names it.
const SAP: u64 = 4;

impl Event {
    fn write(&self) -> Writer {
        match self {
            Event::Type1 {
                xid,
                response,
                poll,
                info,
            } => Writer::new().message(
                2,
                Writer::new()
                    .uint(1, if *xid { 1 } else { 2 })
                    .bool(2, *response)
                    .bool(3, *poll)
                    .uint(4, SAP)
                    .uint(5, SAP)
                    .bytes(6, info),
            ),
            Event::LinkReady => Writer::new().bytes_always(3, &[]),
            Event::Information(data) => Writer::new().bytes_always(4, data),
            Event::Session(e) => Writer::new().message(5, e.write()),
            Event::Other => Writer::new(),
        }
    }
}

/// `ResetReason` and `OpenFailure`, for the log.
pub fn reset_reason(n: u64) -> &'static str {
    match n {
        1 => "local link",
        2 => "remote link",
        3 => "route gone",
        4 => "credit",
        5 => "protocol",
        6 => "queue",
        7 => "idle",
        _ => "unspecified",
    }
}

pub fn open_failure(n: u64) -> &'static str {
    match n {
        1 => "route gone",
        2 => "forbidden",
        3 => "unsupported",
        4 => "busy",
        5 => "protocol",
        _ => "unspecified",
    }
}

pub const OPEN_FAILURE_ROUTE_GONE: u64 = 1;
pub const OPEN_FAILURE_UNSUPPORTED: u64 = 3;
pub const OPEN_FAILURE_BUSY: u64 = 4;

/// `CircuitProfile`: the native DLC/PIU profile, and the session profile.
#[cfg(test)]
pub const PROFILE_NATIVE: u64 = 0;
pub const PROFILE_SESSION_V1: u64 = 1;

/// `NodeReachability`: the router cannot probe the route; a link to the node is up; no link.
pub const REACH_UNSPECIFIED: u64 = 0;
pub const REACH_LINK_ACTIVE: u64 = 1;
pub const REACH_NO_ANSWER: u64 = 3;

pub const RESET_LOCAL_LINK: u64 = 1;
pub const RESET_PROTOCOL: u64 = 5;

/// A message from the concentrator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum In {
    Welcome {
        router_id: Vec<u8>,
        epoch: Vec<u8>,
        display_name: String,
        allowed_netid: String,
        max_information: u64,
        max_window: u64,
    },
    OriginRoutes {
        router_id: Vec<u8>,
        epoch: Vec<u8>,
        routes: Vec<Route>,
    },
    OriginWithdraw {
        router_id: Vec<u8>,
    },
    /// Another router's open toward one of this router's routes.
    IncomingOpen {
        circuit: Vec<u8>,
        target: Option<RouteRef>,
        /// The bytes the opening end takes at first.
        allowance: u64,
        /// The LU route it opens from.
        source: Option<RouteRef>,
        profile: u64,
    },
    /// An open this router accepted is confirmed: events may go.
    OpenReady {
        circuit: Vec<u8>,
    },
    OpenResult {
        request: u64,
        circuit: Vec<u8>,
        accepted: bool,
        allowance: u64,
        reason: u64,
    },
    Event {
        circuit: Vec<u8>,
        event: Event,
    },
    Credit {
        circuit: Vec<u8>,
        allowance: u64,
    },
    Close {
        circuit: Vec<u8>,
    },
    Reset {
        circuit: Vec<u8>,
        reason: u64,
    },
    /// One part of the managed CP address book: each CP with its candidate routes.
    Bindings {
        revision: u64,
        part: u64,
        complete: bool,
        bindings: Vec<(SnaName, Vec<RouteRef>)>,
    },
    /// The concentrator asks whether the node behind one of this router's CP routes can be
    /// reached; it is answered with [`node_probe_result`].
    NodeProbe {
        probe_id: u64,
        target: Option<RouteRef>,
    },
    /// A body this client does not use, or none.
    Other,
}

fn bytes_of(f: &[(u32, Value)], n: u32) -> Vec<u8> {
    pb::get(f, n).map_or(&[][..], Value::bytes).to_vec()
}

fn int_of(f: &[(u32, Value)], n: u32) -> u64 {
    pb::get(f, n).map_or(0, Value::int)
}

/// An envelope read; `None` if it is malformed.
pub fn read(b: &[u8]) -> Option<In> {
    let env = pb::fields(b)?;
    let Some(&(kind, body)) = env.last() else {
        return Some(In::Other);
    };
    let f = pb::fields(body.bytes())?;
    Some(match kind {
        1 => In::Welcome {
            router_id: bytes_of(&f, 1),
            epoch: bytes_of(&f, 2),
            display_name: pb::get(&f, 5).map(Value::text).unwrap_or_default(),
            allowed_netid: pb::get(&f, 6).map(Value::text).unwrap_or_default(),
            max_information: int_of(&f, 8),
            max_window: int_of(&f, 9),
        },
        3 => {
            let snap = pb::fields(pb::get(&f, 2).map_or(&[][..], Value::bytes))?;
            let mut routes = Vec::new();
            for r in pb::all(&snap, 3) {
                // a route this client cannot read (another resource) is left out
                routes.extend(Route::read(r.bytes()));
            }
            In::OriginRoutes {
                router_id: bytes_of(&f, 1),
                epoch: bytes_of(&snap, 1),
                routes,
            }
        }
        4 => In::OriginWithdraw {
            router_id: bytes_of(&f, 1),
        },
        6 => In::IncomingOpen {
            circuit: bytes_of(&f, 1),
            target: pb::get(&f, 3).and_then(|r| RouteRef::read(r.bytes())),
            allowance: int_of(&f, 4),
            source: pb::get(&f, 5).and_then(|r| RouteRef::read(r.bytes())),
            profile: int_of(&f, 6),
        },
        9 => In::OpenReady {
            circuit: bytes_of(&f, 1),
        },
        8 => In::OpenResult {
            request: int_of(&f, 1),
            circuit: bytes_of(&f, 2),
            accepted: int_of(&f, 3) != 0,
            allowance: int_of(&f, 4),
            reason: int_of(&f, 5),
        },
        10 => {
            let event = match f.iter().rev().find(|(n, _)| (2..=5).contains(n)) {
                Some(&(2, t)) => {
                    let t = pb::fields(t.bytes())?;
                    match int_of(&t, 1) {
                        k @ (1 | 2) => Event::Type1 {
                            xid: k == 1,
                            response: int_of(&t, 2) != 0,
                            poll: int_of(&t, 3) != 0,
                            info: bytes_of(&t, 6),
                        },
                        _ => Event::Other,
                    }
                }
                Some(&(3, _)) => Event::LinkReady,
                Some(&(4, d)) => Event::Information(d.bytes().to_vec()),
                Some(&(5, e)) => Event::Session(SessionEvent::read(e.bytes())?),
                _ => Event::Other,
            };
            In::Event {
                circuit: bytes_of(&f, 1),
                event,
            }
        }
        11 => In::Credit {
            circuit: bytes_of(&f, 1),
            allowance: int_of(&f, 2),
        },
        12 => In::Close {
            circuit: bytes_of(&f, 1),
        },
        13 => In::Reset {
            circuit: bytes_of(&f, 1),
            reason: int_of(&f, 2),
        },
        15 if int_of(&f, 1) == 2 => {
            let mut bindings = Vec::new();
            for b in pb::all(&f, 4) {
                let b = pb::fields(b.bytes())?;
                let Some(cp) = pb::get(&b, 2).and_then(|v| SnaName::read(v.bytes())) else {
                    continue;
                };
                let refs = pb::all(&b, 4)
                    .filter_map(|r| RouteRef::read(r.bytes()))
                    .collect();
                bindings.push((cp, refs));
            }
            In::Bindings {
                revision: int_of(&f, 3),
                part: int_of(&f, 5),
                complete: int_of(&f, 6) != 0,
                bindings,
            }
        }
        16 => In::NodeProbe {
            probe_id: int_of(&f, 1),
            target: pb::get(&f, 2).and_then(|r| RouteRef::read(r.bytes())),
        },
        _ => In::Other,
    })
}

fn envelope(field: u32, body: Writer) -> Vec<u8> {
    Writer::new().message(field, body).done()
}

/// This router's whole export.
pub fn publish(epoch: &[u8], revision: u64, routes: &[Route]) -> Vec<u8> {
    let mut w = Writer::new().bytes(1, epoch).uint(2, revision);
    for r in routes {
        w = w.message(3, r.write());
    }
    envelope(2, w)
}

/// An open in the native profile, from one of this router's LU routes.
pub fn open_request(request: u64, target: &RouteRef, allowance: u64, source: &RouteRef) -> Vec<u8> {
    envelope(
        5,
        Writer::new()
            .uint(1, request)
            .message(2, target.write())
            .uint(3, allowance)
            .message(4, source.write()),
    )
}

pub fn refuse(circuit: &[u8], reason: u64) -> Vec<u8> {
    envelope(
        7,
        Writer::new()
            .bytes(1, circuit)
            .bool(2, false)
            .uint(4, reason),
    )
}

/// An open toward this router accepted: the opening end may send this many bytes.
pub fn accept(circuit: &[u8], allowance: u64) -> Vec<u8> {
    envelope(
        7,
        Writer::new()
            .bytes(1, circuit)
            .bool(2, true)
            .uint(3, allowance),
    )
}

pub fn reset(circuit: &[u8], reason: u64) -> Vec<u8> {
    envelope(13, Writer::new().bytes(1, circuit).uint(2, reason))
}

pub fn event(circuit: &[u8], e: &Event) -> Vec<u8> {
    let mut w = Writer::new().bytes(1, circuit);
    w.0.extend(e.write().done());
    envelope(10, w)
}

pub fn credit(circuit: &[u8], allowance: u64) -> Vec<u8> {
    envelope(11, Writer::new().bytes(1, circuit).uint(2, allowance))
}

pub fn close(circuit: &[u8]) -> Vec<u8> {
    envelope(12, Writer::new().bytes(1, circuit))
}

/// The answer to a [`In::NodeProbe`]: one of the `REACH_` values.
pub fn node_probe_result(probe_id: u64, reachability: u64) -> Vec<u8> {
    envelope(17, Writer::new().uint(1, probe_id).uint(2, reachability))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> SnaName {
        SnaName::parse(s).unwrap()
    }

    #[test]
    fn names_are_checked() {
        assert_eq!(name("NETA.B10").name, "B10");
        for bad in ["NETA", "neta.b10", "TOOLONGNET.X", "A.", "A.B.C"] {
            assert!(SnaName::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn an_event_is_one_envelope_with_its_circuit() {
        let id = [7u8; 16];
        let m = event(
            &id,
            &Event::Type1 {
                xid: true,
                response: false,
                poll: true,
                info: vec![],
            },
        );
        // envelope field 10, then circuit_id, then type1 {kind 1, poll_final, dsap 4, ssap 4}
        assert_eq!(&m[..4], &[0x52, 28, 0x0A, 16]);
        assert_eq!(&m[20..], &[0x12, 8, 0x08, 1, 0x18, 1, 0x20, 4, 0x28, 4]);
        assert_eq!(
            read(&m),
            Some(In::Event {
                circuit: id.to_vec(),
                event: Event::Type1 {
                    xid: true,
                    response: false,
                    poll: true,
                    info: vec![]
                }
            })
        );
        // an empty LinkReady is still there
        assert_eq!(event(&id, &Event::LinkReady)[20..], [0x1A, 0]);
        assert_eq!(
            read(&event(&id, &Event::Information(vec![1, 2, 3]))),
            Some(In::Event {
                circuit: id.to_vec(),
                event: Event::Information(vec![1, 2, 3])
            })
        );
    }

    #[test]
    fn an_origin_snapshot_gives_its_routes() {
        let routes = vec![
            Route {
                id: 1,
                generation: 1,
                resource: Resource::ControlPoint(name("SNUSNU.SVC")),
            },
            Route {
                id: 4,
                generation: 1,
                resource: Resource::LogicalUnit {
                    lu: name("SNUSNU.SVC"),
                    hosting_cp: name("SNUSNU.SVC"),
                },
            },
        ];
        // a publish is a RouteSnapshot; the concentrator wraps one in OriginRouteSnapshot
        let snapshot = pb::fields(&publish(&[9; 16], 1, &routes)).unwrap()[0]
            .1
            .bytes()
            .to_vec();
        let origin = Writer::new()
            .message(3, Writer::new().bytes(1, &[5; 16]).bytes(2, &snapshot))
            .done();
        assert_eq!(
            read(&origin),
            Some(In::OriginRoutes {
                router_id: vec![5; 16],
                epoch: vec![9; 16],
                routes
            })
        );
    }

    #[test]
    fn a_welcome_and_an_open_result_read() {
        let w = Writer::new()
            .message(
                1,
                Writer::new()
                    .bytes(1, &[1; 16])
                    .bytes(2, &[2; 16])
                    .text(5, "router")
                    .text(6, "NETA")
                    .uint(8, 16384)
                    .uint(9, 1 << 20),
            )
            .done();
        assert_eq!(
            read(&w),
            Some(In::Welcome {
                router_id: vec![1; 16],
                epoch: vec![2; 16],
                display_name: "router".into(),
                allowed_netid: "NETA".into(),
                max_information: 16384,
                max_window: 1 << 20
            })
        );
        let r = Writer::new()
            .message(8, Writer::new().uint(1, 3).uint(5, 2))
            .done();
        assert_eq!(
            read(&r),
            Some(In::OpenResult {
                request: 3,
                circuit: vec![],
                accepted: false,
                allowance: 0,
                reason: 2
            })
        );
        assert_eq!(read(&[]), Some(In::Other));
    }

    #[test]
    fn a_node_probe_is_read_and_answered() {
        let at = RouteRef {
            router_id: vec![7; 16],
            epoch: vec![8; 16],
            route_id: 2,
            generation: 1,
        };
        // node_probe 16 { probe_id 1, target 2 }
        let m = Writer::new()
            .message(16, Writer::new().uint(1, 41).message(2, at.write()))
            .done();
        assert_eq!(
            read(&m),
            Some(In::NodeProbe {
                probe_id: 41,
                target: Some(at)
            })
        );
        // node_probe_result 17 { probe_id 1, reachability 2 }
        let answer = node_probe_result(41, REACH_LINK_ACTIVE);
        let r = pb::fields(&answer).unwrap();
        assert_eq!(r[0].0, 17);
        let body = pb::fields(r[0].1.bytes()).unwrap();
        assert_eq!(
            (int_of(&body, 1), int_of(&body, 2)),
            (41, REACH_LINK_ACTIVE)
        );
    }

    #[test]
    fn the_session_profiles_events_are_written_and_read() {
        let id = [3u8; 16];
        let bind = vec![0, 0, 0x6B, 0x80, 0, 0x31, 1];
        // circuit_event 10 { circuit_id, session_event 5 { bind_request 1 } }
        let m = event(
            &id,
            &Event::Session(SessionEvent::BindRequest(bind.clone())),
        );
        assert_eq!(&m[20..24], &[0x2A, 9, 0x0A, 7]);
        assert_eq!(&m[24..], &bind[..]);
        let pacing = event(
            &id,
            &Event::Session(SessionEvent::PacingCredit {
                normal: 1,
                expedited: 0,
            }),
        );
        // session_event { pacing_credit 4 { normal 1 } }
        assert_eq!(&pacing[20..], &[0x2A, 4, 0x22, 2, 0x08, 1]);
        for e in [
            SessionEvent::BindRequest(bind.clone()),
            SessionEvent::BindResult {
                accepted: true,
                unit: vec![0, 0, 0xEB, 0x80, 0, 0x31],
            },
            SessionEvent::BindResult {
                accepted: false,
                unit: vec![0, 0, 0xEF, 0x90, 0, 8, 1, 0, 0, 0x31],
            },
            SessionEvent::Information {
                expedited: false,
                unit: vec![0, 1, 0x0B, 0x91, 0x20, 9],
            },
            SessionEvent::Information {
                expedited: true,
                unit: vec![0, 2, 0x4B, 0x80, 0, 0xC9],
            },
            SessionEvent::PacingCredit {
                normal: 1,
                expedited: 0,
            },
            SessionEvent::Unbind(vec![0, 0, 0x6B, 0x80, 0, 0x32, 1]),
        ] {
            assert_eq!(
                read(&event(&id, &Event::Session(e.clone()))),
                Some(In::Event {
                    circuit: id.to_vec(),
                    event: Event::Session(e)
                })
            );
        }
        // a session event of a kind not known is not a malformed message
        let unknown = Writer::new()
            .message(
                10,
                Writer::new()
                    .bytes(1, &id)
                    .message(5, Writer::new().bytes(9, &[1])),
            )
            .done();
        assert_eq!(
            read(&unknown),
            Some(In::Event {
                circuit: id.to_vec(),
                event: Event::Session(SessionEvent::Other)
            })
        );
        assert_eq!(SessionEvent::Unbind(vec![0; 7]).charged(), 7);
        assert_eq!(
            SessionEvent::PacingCredit {
                normal: 1,
                expedited: 0
            }
            .charged(),
            0
        );
    }

    #[test]
    fn an_incoming_open_its_decision_and_its_confirmation() {
        let route = |id| RouteRef {
            router_id: vec![1; 16],
            epoch: vec![2; 16],
            route_id: id,
            generation: 1,
        };
        let open = Writer::new()
            .message(
                6,
                Writer::new()
                    .bytes(1, &[4; 16])
                    .bytes(2, &[5; 16])
                    .message(3, route(2).write())
                    .uint(4, 65536)
                    .message(5, route(7).write())
                    .uint(6, PROFILE_SESSION_V1),
            )
            .done();
        assert_eq!(
            read(&open),
            Some(In::IncomingOpen {
                circuit: vec![4; 16],
                target: Some(route(2)),
                allowance: 65536,
                source: Some(route(7)),
                profile: PROFILE_SESSION_V1
            })
        );
        // an open that names no profile is the native one
        let native = Writer::new()
            .message(6, Writer::new().bytes(1, &[4; 16]))
            .done();
        assert!(matches!(
            read(&native),
            Some(In::IncomingOpen {
                profile: PROFILE_NATIVE,
                target: None,
                ..
            })
        ));
        // open_decision 7 { circuit_id, accept, receive_allowance_bytes }
        let yes = accept(&[4; 16], 16384);
        assert_eq!(&yes[..2], &[0x3A, 24]);
        assert_eq!(&yes[20..], &[0x10, 1, 0x18, 0x80, 0x80, 0x01]);
        // ... or { circuit_id, reason }
        assert_eq!(
            &refuse(&[4; 16], OPEN_FAILURE_BUSY)[20..],
            &[0x20, OPEN_FAILURE_BUSY as u8]
        );
        let ready = Writer::new()
            .message(9, Writer::new().bytes(1, &[4; 16]))
            .done();
        assert_eq!(
            read(&ready),
            Some(In::OpenReady {
                circuit: vec![4; 16]
            })
        );
        assert_eq!(
            read(&reset(&[4; 16], RESET_LOCAL_LINK)),
            Some(In::Reset {
                circuit: vec![4; 16],
                reason: RESET_LOCAL_LINK
            })
        );
    }
}
