//! The guest's service-processor interface: the roles of the image profile its methods are
//! answered at, what answers at each, and the counts the answering keeps.  (The service
//! processor itself -- the CE messages, their acknowledgements, the DMA to it -- is the
//! `solstice-sp` crate's, reached through the machine; its battery clock and its power-off are
//! the system's.)

use solstice_sp::{Answer, ClockFields};

/// The guest's service-processor interface: each role of the image profile the interface is
/// answered at, and what answers there.  The entries are armed at their first body instruction,
/// so an answer returns to the caller before a frame is built.
pub const INTERFACE_SITES: [(&str, InterfaceCall); 7] = [
    ("sp.mailbox.send", InterfaceCall::Send { resident: false }),
    ("sp.mailbox.send_resident", InterfaceCall::Send { resident: true }),
    ("sp.mailbox.ack_sync", InterfaceCall::AckSynchReceive),
    ("sp.mailbox.ack_async", InterfaceCall::AckAsynchReceive),
    ("sp.dma_to_sp", InterfaceCall::DmaToSp),
    ("sp.pure_virtual", InterfaceCall::AbstractMethod),
    ("sp.service_log_add", InterfaceCall::ServiceLogAdd),
];

/// One entry of the guest's service-processor interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterfaceCall {
    Send { resident: bool },
    AckSynchReceive,
    AckAsynchReceive,
    DmaToSp,
    AbstractMethod,
    ServiceLogAdd,
}

/// What the service processor's answer is to the guest: the return code of the send (0 sent,
/// 1 the interface's own failing path, which every decline takes) and the action, named --
/// `ok`, `poweroff` (the SP removes power: the run ends), `ipl` (the SP cycles the processor's
/// power and starts an IPL) or `decline:<reason>`.
pub fn action(a: Answer) -> (u32, String) {
    match a {
        Answer::Performed { .. } => (0, "ok".to_string()),
        Answer::PowerOff => (0, "poweroff".to_string()),
        Answer::Ipl => (0, "ipl".to_string()),
        Answer::Decline(r) => (1, format!("decline:{r}")),
    }
}

/// `Y-M-D H:M:S`, as the operator log writes the clock.
pub fn clock_text(c: ClockFields) -> String {
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", c.year, c.month, c.day, c.hour, c.minute, c.second)
}

/// The service processor's side of the guest's interface object: the counts it keeps.
#[derive(Debug, Default)]
pub struct SpInterface {
    pub echo_max: u64,
    pub echoed: u64,
    pub dma_echo_max: u64,
    pub dma_echoed: u64,
    /// Messages whose bytes did not translate.
    pub unreadable: u64,
    /// (step, caller, object) at the abstract trap.
    pub abstract_calls: Vec<(u64, String, u64)>,
    pub(crate) abstract_seen: Vec<u64>,
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(SpInterface { echo_max, echoed, dma_echo_max, dma_echoed, unreadable, abstract_calls, abstract_seen });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interface_names_its_sites_and_the_answer_to_each() {
        assert_eq!(INTERFACE_SITES.len(), 7);
        assert_eq!(action(Answer::PowerOff), (0, "poweroff".to_string()));
        assert_eq!(action(Answer::Decline(solstice_sp::Reason::NoClockDeclared)), (1, "decline:no battery clock declared".to_string()));
        assert_eq!(clock_text(ClockFields { year: 2026, month: 9, day: 27, hour: 16, minute: 3, second: 7 }), "2026-09-27 16:03:07");
    }
}
