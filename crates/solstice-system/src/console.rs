//! The operator's console: the machine's twinax display served to a TN5250 client, and the
//! operator's input handed to the display's controller.  One [`Console`] per twinax station:
//! the system console (0.0) and every other display the chassis declares, each on its own
//! listener.
//!
//! A `Console` owns the TN5250 link ([`crate::link`]) when the chassis enables it, and the
//! input queue between the link's threads and the machine: an operator record is a
//! [`Record`] -- a keystroke's inbound record, a key with no aid record (Sys Req, Attn), or
//! the client's negative response to a write (its four-byte sense code and the step of the
//! write it answers).  The machine hands queued records to the display's controller when its
//! scheduler says the bus should look (the system's `forward_input`).
//!
//! A record is bound to the read that armed it: when the controller takes the read away (a
//! retract, a station going down, an UNBIND) the records still queued here for it are
//! discarded, and said so.
//!
//! The link's threads never write the trace or the events themselves: what they would say is
//! queued as [`Deferred`] work, and the machine's thread says it when it next looks at the
//! console.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use solstice_devices::StationModel;
use solstice_machine_ppcas::machine::Shared;

use crate::link::{self, ConsoleLink, Handlers};
use crate::panel::ConsolePanels;
use crate::panel_feed::PanelFeed;
use crate::twinax::Endpoint;

/// What an operator record is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A keystroke's inbound record.
    Aid,
    SysReq,
    Attn,
    /// The client rejected a write: `sense` and `write`.
    Negative,
    /// A native protocol client's record ([`Console::serve_native`]).
    Native,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Aid => "aid",
            Kind::SysReq => "sysreq",
            Kind::Attn => "attn",
            Kind::Negative => "negative",
            Kind::Native => "native",
        }
    }
}

/// One queued operator record: when it arrived (the instruction count near it), the inbound
/// record and the length of the panel it answers; a negative response's sense code and the
/// step of the write it answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub kind: Kind,
    pub step: u64,
    pub rec: Vec<u8>,
    pub framelen: usize,
    pub sense: Vec<u8>,
    pub write: u64,
}

/// What a link thread owes the machine's thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deferred {
    /// A trace line.
    Say(String),
    /// A line of the link's own, for the panels' events.
    LinkLine(String),
    /// The operator's record, for the panels.
    Operator(Vec<u8>),
    /// A key with no aid record, for the panels.
    OperatorKey(String),
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One per twinax station.
pub struct Console {
    /// Its twinax address ("0.0", the system console, is the one the run loop and the front
    /// panel watch).
    pub name: String,
    pub primary: bool,
    /// Where its TN5250 listener binds, once started the port it bound; `None`: no listener.
    pub listen: Option<Endpoint>,
    pub link: Option<ConsoleLink>,
    /// A station's own panels; the console's are the system unit's.
    pub panels: Option<ConsolePanels>,
    inbox: Arc<Mutex<Vec<Record>>>,
    deferred: Arc<Mutex<Vec<Deferred>>>,
    /// Sys Req was pressed: the next record is its message.
    pub sysreq_open: Arc<AtomicBool>,
    /// Records the operator sent.
    pub inputs: Arc<AtomicU64>,
    shared: Shared,
    /// The front panel's feed, for the console's fact (the system console's only).
    feed: Option<PanelFeed>,
    /// The attached display station as the front panel names it (`3477-FC`).
    station_name: Option<String>,
    /// The terminal type of the machine's native protocol, served from the listener's start
    /// ([`Console::serve_native`]).
    native: Option<String>,
}

impl Console {
    pub fn new(name: &str, listen: Option<Endpoint>, panels: Option<ConsolePanels>, shared: Shared) -> Console {
        Console {
            name: name.to_string(),
            primary: name == "0.0",
            listen,
            link: None,
            panels,
            inbox: Arc::new(Mutex::new(Vec::new())),
            deferred: Arc::new(Mutex::new(Vec::new())),
            sysreq_open: Arc::new(AtomicBool::new(false)),
            inputs: Arc::new(AtomicU64::new(0)),
            shared,
            feed: None,
            station_name: None,
            native: None,
        }
    }

    /// The front panel's wire and the station's name, before `start`.
    pub fn set_wire(&mut self, wire: PanelFeed, station_name: Option<String>) {
        self.feed = Some(wire);
        self.station_name = station_name;
    }

    /// The trace lines' prefix.
    pub fn tag(&self) -> String {
        if self.primary {
            "CONSOLE| ".to_string()
        } else {
            format!("TWINAX {}| ", self.name)
        }
    }

    /// Open the TN5250 listener when the chassis declares one; `station` is the display station
    /// the bus attached for this device, whose terminal type a client must announce.  Returns
    /// whether a link listens; a port this host cannot bind is refused by name.
    pub fn start(&mut self, station: Option<&StationModel>) -> Result<bool, String> {
        let Some(listen) = &self.listen else {
            if let (true, Some(wire)) = (self.primary, &self.feed) {
                wire.console(None, 0, self.station_name.as_deref(), &[]); // the front panel's fact: no listener
            }
            return Ok(false);
        };
        let on_clients: Option<link::ClientsHandler> = match (&self.feed, self.primary) {
            (Some(wire), true) => {
                let (wire, station, addresses) = (wire.clone(), self.station_name.clone(), listen.addresses.clone());
                Some(Arc::new(move |n: usize, port: u16| {
                    wire.console(Some(port), n, station.as_deref(), &addresses);
                }))
            }
            _ => None,
        };
        let tag = self.tag();
        let what = if self.primary { "console".to_string() } else { format!("twinax station {}", self.name) };
        let (inbox, deferred, sysreq_open, inputs, shared) =
            (self.inbox.clone(), self.deferred.clone(), self.sysreq_open.clone(), self.inputs.clone(), self.shared.clone());
        let on_input = {
            let (inbox, deferred, sysreq_open, inputs, shared, tag) =
                (inbox.clone(), deferred.clone(), sysreq_open.clone(), inputs.clone(), shared.clone(), tag.clone());
            move |rec: &[u8], framelen: usize| {
                let step = shared.instructions_retired();
                shared.set_keystroke(true);
                inputs.fetch_add(1, Ordering::Relaxed);
                sysreq_open.store(false, Ordering::Relaxed);
                lock(&inbox).push(Record { kind: Kind::Aid, step, rec: rec.to_vec(), framelen, sense: Vec::new(), write: 0 });
                shared.input_arrived();
                let mut d = lock(&deferred);
                d.push(Deferred::Say(format!(
                    "{tag}operator input {} -> queued (answers the {framelen:#x}-byte panel, step {step})",
                    link::record_head(rec)
                )));
                d.push(Deferred::Operator(rec.to_vec()));
            }
        };
        let on_key = {
            let (inbox, deferred, sysreq_open, shared, tag) = (inbox.clone(), deferred.clone(), sysreq_open.clone(), shared.clone(), tag.clone());
            move |name: &str| {
                // Sys Req and Attn are honoured with the keyboard locked -- when no read is
                // armed -- so they never wait
                let step = shared.instructions_retired();
                shared.set_keystroke(true);
                let kind = if name == "sysreq" { Kind::SysReq } else { Kind::Attn };
                lock(&inbox).push(Record { kind, step, rec: Vec::new(), framelen: 0, sense: Vec::new(), write: 0 });
                if kind == Kind::SysReq {
                    sysreq_open.store(true, Ordering::Relaxed);
                }
                shared.input_arrived();
                let mut d = lock(&deferred);
                d.push(Deferred::Say(format!("{tag}operator key {} -> queued (step {step})", name.to_uppercase())));
                d.push(Deferred::OperatorKey(name.to_string()));
            }
        };
        let on_error = {
            let (inbox, deferred, shared, tag) = (inbox.clone(), deferred.clone(), shared.clone(), tag.clone());
            move |sense: &[u8], write: u64| {
                // the terminal's rejection answers a write, not a read: no discard takes it away
                let step = shared.instructions_retired();
                shared.set_keystroke(true);
                lock(&inbox).push(Record { kind: Kind::Negative, step, rec: Vec::new(), framelen: 0, sense: sense.to_vec(), write });
                shared.input_arrived();
                lock(&deferred).push(Deferred::Say(format!(
                    "{tag}the terminal's negative response, sense {}, to the write of step {write} -> queued (step {step})",
                    link::hex(sense)
                )));
            }
        };
        let log = {
            let (deferred, tag) = (deferred.clone(), tag.clone());
            move |s: &str| {
                let mut d = lock(&deferred);
                d.push(Deferred::Say(format!("{tag}{s}")));
                d.push(Deferred::LinkLine(s.to_string()));
            }
        };
        let handlers = Handlers {
            on_input: Some(Arc::new(on_input)),
            on_key: Some(Arc::new(on_key)),
            on_error: Some(Arc::new(on_error)),
            on_clients,
            log: Arc::new(log),
        };
        let query_client = std::env::var_os("SOLSTICE_DEBUG_CLIENT_QUERY").is_some_and(|v| !v.is_empty());
        let terminal_type = station.map(StationModel::terminal_type);
        let link = ConsoleLink::new(listen.port, &listen.addresses, terminal_type.as_deref(), &what, handlers, query_client);
        link.enable_placeholder("starting");
        // the native protocol before the listener opens: no client announcing it is refused
        self.native_on(&link);
        link.start()?;
        self.listen = Some(Endpoint { addresses: listen.addresses.clone(), port: link.port() });
        self.link = Some(link);
        Ok(true)
    }

    /// Serve also clients of the machine's native protocol, which announce `terminal_type`
    /// ([`ConsoleLink::serve_native`]): each record one sends is queued as a [`Kind::Native`]
    /// record.  Before [`Console::start`], the listener serves it from its first client; after,
    /// from now on.  Nothing without a listener.
    pub fn serve_native(&mut self, terminal_type: &str) {
        self.native = Some(terminal_type.to_string());
        if let Some(link) = &self.link {
            self.native_on(link);
        }
    }

    fn native_on(&self, link: &ConsoleLink) {
        let Some(terminal_type) = &self.native else { return };
        let (inbox, deferred, shared, tag) = (self.inbox.clone(), self.deferred.clone(), self.shared.clone(), self.tag());
        link.serve_native(
            terminal_type,
            Arc::new(move |rec: &[u8]| {
                let step = shared.instructions_retired();
                shared.set_keystroke(true);
                lock(&inbox).push(Record { kind: Kind::Native, step, rec: rec.to_vec(), framelen: 0, sense: Vec::new(), write: 0 });
                shared.input_arrived();
                lock(&deferred).push(Deferred::Say(format!("{tag}native record {} -> queued (step {step})", link::hex(&rec[..rec.len().min(4)]))));
            }),
        );
    }

    /// The run ended: the listener closes and every client is let go.  Re-runnable; a console
    /// with no listener has nothing to close.
    pub fn close(&self) {
        if let Some(link) = &self.link {
            link.close();
        }
    }

    /// The queued records, in order, removed from the queue.
    pub fn take(&self) -> Vec<Record> {
        std::mem::take(&mut *lock(&self.inbox))
    }

    /// Queue a record as the link's threads do (a test's operator).
    #[cfg(test)]
    pub(crate) fn queue(&self, r: Record) {
        lock(&self.inbox).push(r);
    }

    /// Nothing is queued.
    pub fn idle(&self) -> bool {
        lock(&self.inbox).is_empty()
    }

    /// What the link's threads owe the machine's thread, in order.
    pub fn take_deferred(&self) -> Vec<Deferred> {
        std::mem::take(&mut *lock(&self.deferred))
    }

    /// The read the queued keystrokes answered is gone: they are taken out of the queue, for
    /// the system to say so.  Keys (Sys Req, Attn) and negative responses answer no read and
    /// stay.
    pub fn discard(&self) -> Vec<Record> {
        let mut inbox = lock(&self.inbox);
        let (gone, kept): (Vec<Record>, Vec<Record>) = inbox.drain(..).partition(|r| r.kind == Kind::Aid);
        *inbox = kept;
        gone
    }
}
