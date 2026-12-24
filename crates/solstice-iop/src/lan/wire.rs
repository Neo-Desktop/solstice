//! The wire: frames put on it ([`LanIoa::transmit`]) and how and when the port looks at it
//! while a line is up (see [`WIRE_POLL`]), handing each frame to what takes it.
//!
//! Reference: IEEE Std 802.3, the MAC frame and its length/type field (docs/references.md).

use super::*;

/// How the port looks at the wire while a line is up.  Its steps are the bus's clock -- the
/// time base -- written at the reference rate ([`REFERENCE_RATE`]) and scaled to the machine's
/// declared `clock.rate`.
///
/// * IDLE -- the last looks found nothing: it looks every [`WIRE_POLL`] as a POLL
///   ([`Ioa::next_poll`]), which the bus ticks at but which does not make it busy, so a line
///   that is up and quiet leaves the machine's idle throttle alone.  A wire that says when a
///   frame arrives ([`EthernetPort::wakes`]: a TAP interface given the machine's waker) needs
///   no idle look at all: the port looks at every tick of the bus, and the wire's waker has
///   the machine tick it, so a quiet line does not cap the guest's idle naps.
/// * ACTIVE -- a look found frames, or the port just sent one (an answer is likely): it looks
///   every [`WIRE_POLL_ACTIVE`] as a deadline of its own, busy, and goes back to idle after
///   [`WIRE_ACTIVE_GRACE`] looks in a row find nothing.
///
/// A look takes at most [`WIRE_BURST`] frames, or [`WIRE_BURST_DEEP`] when the last look took
/// all it could (the host's queue is deep); and never so many that the unit would hold more
/// than [`WIRE_BACKLOG_MAX`] records the guest has not taken ([`Ioa::inbound_queued`]):
/// past that the frames wait in the host's bounded queue, where one arriving at a full queue
/// is counted, not in the unit's, which every controller's records share.
pub const WIRE_POLL: Declared<u64> = Declared::new(
    20_000,
    "declared — time-base ticks (at the reference rate, scaled to clock.rate) between the port's looks at a quiet wire while a line is up (a poll: not busy)",
);
pub const WIRE_POLL_ACTIVE: Declared<u64> = Declared::new(
    2_000,
    "declared — time-base ticks (at the reference rate, scaled to clock.rate) between the port's looks at the wire while frames flow (a deadline: busy)",
);
pub const WIRE_ACTIVE_GRACE: Declared<u32> = Declared::new(
    8,
    "declared — looks in a row that find nothing before the port goes back to looking at WIRE_POLL",
);
/// The most frames one look takes off the wire.
pub const WIRE_BURST: Declared<usize> = Declared::new(
    16,
    "declared — the most frames one look takes off the wire; the rest wait for the next",
);
pub const WIRE_BURST_DEEP: Declared<usize> = Declared::new(
    64,
    "declared — the most frames one look takes when the last took all it could",
);
pub const WIRE_BACKLOG_MAX: Declared<usize> = Declared::new(
    32,
    "declared — the most inbound records the unit holds unposted before the port leaves frames in the host's queue",
);

/// The most frames a TAP interface holds for the port between its looks at the wire.
pub const WIRE_QUEUE_MAX: Declared<usize> = Declared::new(
    TAP_QUEUE_MAX,
    "declared — the most frames the host's TAP interface queues for the port; one arriving at a full queue is dropped and counted",
);

/// What the port makes of one frame from the wire.
pub(super) enum Taken {
    /// It goes up to the system as this record.
    Up(InboundRecord),
    /// It is not addressed to the port or the system: another station's.
    NotOurs,
    /// It is for the port and nothing takes it -- and why, when it is malformed.
    Dropped(Option<String>),
}

impl LanIoa {
    /// The wire's description, for the banner and the report: with why it ended, once it has.
    pub fn wire_description(&self) -> String {
        let d = self.wire.as_ref().map(|w| w.describe()).unwrap_or_else(|| "no wire".into());
        match self.wire_end() {
            Some(why) => format!("{d}; its reader ended: {why}"),
            None => d,
        }
    }

    /// Why the wire's reader ended, if it has: what a tick noted, else the wire asked now -- a
    /// reader that died after the last tick still shows in the end-of-run report.
    pub(super) fn wire_end(&self) -> Option<String> {
        self.wire_ended.clone().or_else(|| self.wire.as_ref().and_then(|w| w.ended()))
    }

    /// Put a frame on the wire, counting it: true when it went.  Only a frame sent is noted as
    /// sent; one the wire refused is noted as not sent.
    pub(super) fn transmit(&mut self, frame: &[u8], step: u64, what: &str) -> bool {
        // The LLC layer counts every frame it hands the adapter out, whether or not the wire
        // then carries it; one the failed adapter refuses is an out-discard.
        if self.link.mac_failed {
            self.mib.interface.out_discard();
        } else {
            self.mib.interface.sent(frame.len(), &frame[..6.min(frame.len())]);
        }
        let (lost_before, failed_before) = (self.link.lost_carrier, self.link.mac_failed);
        if !self.carrier_for(step, what) {
            self.mac_lost_carrier(lost_before, failed_before);
            return false;
        }
        let Some(w) = self.wire.as_mut() else {
            self.frames_dropped += 1;
            return false;
        };
        if let Err(why) = w.send(frame) {
            if self.lost_on_send(step, what) {
                self.mac_lost_carrier(lost_before, failed_before);
                return false;
            }
            self.frames_dropped += 1;
            self.notes.push(format!("{FAILED}step {step} frame not sent ({what}): {why}"));
            return false;
        }
        // Sent without error: the MAC statistics count the frame and the bytes the adapter
        // was handed, and the adapter receives its own copy of one sent to broadcast, an IP
        // multicast group or its own address -- the address in use, the configured one when
        // the line names one.
        self.mac_stats.add(counters::MacCounter::TxFrames, 1);
        self.mac_stats.add(counters::MacCounter::TxBytes, frame.len() as u32);
        let dst = &frame[..6.min(frame.len())];
        if dst == [0xff; 6] || dst == self.address() || dst.starts_with(&[0x01, 0x00, 0x5e]) {
            self.mac_stats.received(frame.len());
        }
        self.carrier_seen();
        self.frames_out += 1;
        self.trace.sent(frame, step);
        self.sent_on_wire(step);
        self.notes.push(format!("LAN| step {step} sent {} bytes to {}: {what}", frame.len(), fmt_mac(&frame[..6])));
        true
    }

    /// A transmit that found no carrier (see [`link`]): the dot3 MIB counts each, the MAC
    /// statistics area one when they failed the adapter (the fifth in a row).
    fn mac_lost_carrier(&mut self, lost_before: u32, failed_before: bool) {
        let failed = !failed_before && self.link.mac_failed;
        if failed || self.link.lost_carrier > lost_before {
            self.mac_stats.dot3_carrier_sense_errors = self.mac_stats.dot3_carrier_sense_errors.wrapping_add(1);
        }
        if failed {
            self.mac_stats.add(counters::MacCounter::CarrierLosses, 1);
        }
    }

    /// Throw away what the wire delivered while no SAP is open: nothing on the system
    /// takes it, and held until a line varies on it would arrive stale.
    pub(super) fn discard_wire(&mut self, step: u64) {
        let mut n = 0u64;
        for _ in 0..WIRE_QUEUE_MAX.value() {
            if self.wire.as_mut().and_then(|w| w.recv()).is_none() {
                break;
            }
            n += 1;
        }
        if n > 0 {
            self.frames_discarded += n;
            self.notes.push(format!("{FAILED}step {step} {n} frames from the wire discarded: no SAP is open"));
        }
    }

    /// The port sent a frame at `step`: an answer is likely, so it looks at the wire soon.
    fn sent_on_wire(&mut self, step: u64) {
        self.active = WIRE_ACTIVE_GRACE.value();
        let soon = step + self.ticks(WIRE_POLL_ACTIVE.value());
        self.next_look = Some(self.next_look.map_or(soon, |at| at.min(soon)));
    }

    /// Take what the wire delivered, while a line is up, and say when to look next (see
    /// [`WIRE_POLL`]).  Every frame is the wire's, so one that does not hold together is
    /// dropped and counted, never read past.
    /// Called only while a SAP is open: [`Ioa::tick`] discards what arrives otherwise.
    pub(super) fn look_at_wire(&mut self, step: u64) -> Vec<InboundRecord> {
        let mut out = Vec::new();
        let was_active = self.active > 0;
        let burst = if self.deep { WIRE_BURST_DEEP.value() } else { WIRE_BURST.value() };
        let mut taken = 0usize;
        let mut full = false;
        let mut looked = false;
        loop {
            if taken == burst {
                full = true;
                break;
            }
            if self.queued + out.len() >= WIRE_BACKLOG_MAX.value() {
                full = true;
                break;
            }
            looked = true;
            let Some(frame) = self.wire.as_mut().and_then(|w| w.recv()) else { break };
            taken += 1;
            if frame.len() < 14 {
                self.frames_dropped += 1;
                self.rx_undelivered += 1;
                self.notes.push(format!("{FAILED}step {step} a {}-byte frame has no whole Ethernet header: dropped", frame.len()));
                continue;
            }
            // The adapter takes no frame longer than 1514 bytes (its FCS off): nothing longer
            // is looked into, recorded or composed into a record, whatever the wire hands over.
            if frame.len() > MAX_FRAME {
                self.frames_dropped += 1;
                self.rx_undelivered += 1;
                self.notes.push(format!(
                    "{FAILED}step {step} a {}-byte frame is longer than the adapter's {MAX_FRAME}: dropped",
                    frame.len()
                ));
                continue;
            }
            let dst = &frame[0..6];
            let unicast_or_broadcast = self.for_adapter(dst);
            // The adapter takes its own address and broadcasts (and the groups the IP assist
            // takes, counted below once taken): the interface counts them in, whatever
            // becomes of them.
            // An IPX frame when no IPX task runs is thrown away before the LLC layer: a MAC
            // discard the LLC layer never sees.
            let ipx = unicast_or_broadcast && ipx::ipx_framing(&frame).is_some();
            if ipx {
                self.mac_stats.add(counters::MacCounter::RxDiscarded, 1);
            } else if unicast_or_broadcast {
                self.mac_stats.received(frame.len());
                self.mib.interface.received(frame.len(), &frame[0..6]);
            }
            // IPv4 and ARP for the IP assist: Ethernet II on SAP 00, SNAP on SAP AA, each
            // while its SAP is open (see IpFraming); otherwise the frame is any SAP's.
            let assisted = if self.ip.assist_running() {
                IpFraming::parse(&frame)
                    .filter(|(f, kind, _)| matches!(kind, 0x0800 | 0x0806) && self.saps.iter().any(|s| s.sap == f.sap()))
            } else {
                None
            };
            let taken = if let Some((framing, 0x0806, a)) = assisted {
                // The IP assist answers ARP itself once it knows the system's address.
                if unicast_or_broadcast {
                    self.frames_in += 1;
                    self.trace.received(&frame, step);
                    let a = a.to_vec();
                    self.assisted_frame(framing, &frame);
                    self.ip_assist_arp(framing, &a, step);
                    continue;
                }
                Taken::NotOurs
            } else if let Some((framing, _, d)) = assisted {
                if unicast_or_broadcast || dst[0] & 1 == 1 {
                    let d = d.to_vec();
                    let group_taken = !unicast_or_broadcast;
                    if group_taken {
                        self.mac_stats.received(frame.len());
                        self.mib.interface.received(frame.len(), &frame[0..6]);
                    }
                    self.assisted_frame(framing, &frame);
                    self.ip_assist_ip(framing, dst[0] & 1 == 1, &d)
                } else {
                    Taken::NotOurs
                }
            } else if !unicast_or_broadcast {
                Taken::NotOurs
            } else if let Some(framing) = ipx::ipx_framing(&frame) {
                // No IPX-assist task takes it (see `ipx`): never unit data.
                Taken::Dropped(self.ipx.drop_frame(framing))
            } else if let Some(recs) = self.station_frame(&frame, step) {
                // A link station's frame (LLC type 2): what it sends up, if anything.
                self.frames_in += 1;
                out.extend(recs);
                continue;
            } else {
                match self.receive(&frame) {
                    Some(r) => Taken::Up(r),
                    None => Taken::Dropped(None),
                }
            };
            if !matches!(taken, Taken::NotOurs) {
                self.trace.received(&frame, step);
            }
            match taken {
                Taken::Up(r) => {
                    self.frames_in += 1;
                    self.notes.push(format!("LAN| step {step} received {}", r.why));
                    out.push(r);
                }
                Taken::NotOurs => self.frames_ignored += 1,
                Taken::Dropped(why) => {
                    self.frames_dropped += 1;
                    self.rx_undelivered += 1;
                    if let Some(why) = why {
                        self.notes.push(format!("{FAILED}step {step} dropped from the wire: {why}"));
                    }
                }
            }
        }
        // A look is one that asked the wire: a backlog already at its bound asks nothing.
        if looked {
            self.looks += 1;
            if was_active {
                self.looks_active += 1;
            }
        }
        self.deep = full && taken > 0;
        if taken > 0 || full {
            self.active = WIRE_ACTIVE_GRACE.value();
        } else {
            self.active = self.active.saturating_sub(1);
        }
        let wait = self.ticks(if self.active > 0 { WIRE_POLL_ACTIVE.value() } else { WIRE_POLL.value() });
        let next = step + wait;
        // A frame sent while this look ran may already have asked for a sooner one.
        self.next_look = Some(match self.next_look {
            Some(at) if at > step => at.min(next),
            _ => next,
        });
        out
    }

    /// Idle on a wire that says when a frame arrives ([`EthernetPort::wakes`]): no timer
    /// looks at it; every tick does (the bus is ticked when the wire wakes the machine).
    pub(super) fn idle_on_waking_wire(&self) -> bool {
        self.active == 0 && self.wire.as_ref().is_some_and(|w| w.wakes())
    }

    /// When the port looks at the wire next, while a line is up and its adapter runs: a failed
    /// adapter takes nothing from the wire, so it names no step (a stale one would be ticked
    /// at every step and keep the bus busy for as long as the system takes to restart the line).
    pub(super) fn next_look_at(&self) -> Option<u64> {
        (self.wire.is_some() && !self.saps.is_empty() && !self.link.mac_failed).then(|| self.next_look.unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::tests::*;

    #[test]
    fn no_frame_of_any_length_or_content_panics_the_port() {
        // What the wire delivers is never trusted: every length up to 64, under every
        // type the port looks into, filled with bytes that look like headers and bytes
        // that do not.
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let mut step = 1;
        for fill in [0x00u8, 0xff, 0x45, 0x40, 0x4f, 0x03] {
            for kind in [[0x08u8, 0x00], [0x08, 0x06], [0x00, 0x03], [0x00, 0x40], [0x86, 0xdd]] {
                for dst in [DEFAULT_MAC.value(), [0xff; 6], [0x01, 0, 0x5e, 0, 0, 1]] {
                    for len in 0..64usize {
                        let mut f = vec![fill; len];
                        let head = dst.len().min(len);
                        f[..head].copy_from_slice(&dst[..head]);
                        if len >= 14 {
                            f[12..14].copy_from_slice(&kind);
                        }
                        wire.deliver(f);
                    }
                    // Take everything the wire holds.
                    while !wire.inbound.borrow().is_empty() {
                        step += WIRE_POLL.value();
                        lan.tick(step);
                    }
                }
            }
        }
        assert!(lan.frames_dropped > 0);
    }

    #[test]
    fn what_the_wire_delivers_while_no_sap_is_open_is_discarded_not_held() {
        let wire = solstice_devices::FakePort::new();
        let mut lan = LanIoa::new(ActivationLog::default()).with_wire(Box::new(wire.clone()));
        let mut f = vec![0xff; 6];
        f.extend_from_slice(&[2, 0, 0, 0, 0, 1, 0x86, 0xdd]);
        f.resize(60, 0);
        for _ in 0..3 {
            wire.deliver(f.clone());
        }
        assert!(lan.tick(1).is_empty());
        assert_eq!(lan.frames_discarded, 3);
        assert!(wire.inbound.borrow().is_empty());
        assert_eq!(lan.next_deadline(), None, "no look is scheduled while no SAP is open");
        // A line varies on: only what arrives from now on goes up.
        lan.saps.push(Sap { sap: SAP_TYPE_USER, kind: 1, flags: SAP_OWNS_UNIT_DATA, correlator: 5, conn: 8, stats: SapStats::default() });
        assert!(lan.tick(2).is_empty(), "nothing stale");
        wire.deliver(f);
        assert_eq!(lan.tick(2 + WIRE_POLL.value()).len(), 1);
    }

    #[test]
    fn another_stations_unicast_is_ignored_not_dropped() {
        let (mut lan, wire) = port_with_wire();
        let mut f = vec![0x02, 0, 0, 0, 0, 9];
        f.extend_from_slice(&[2, 0, 0, 0, 0, 1, 0x86, 0xdd]);
        f.resize(60, 0);
        wire.deliver(f);
        assert!(lan.tick(1).is_empty());
        assert_eq!((lan.frames_ignored, lan.frames_dropped), (1, 0));
    }

    /// When the port next wants to be ticked, deadline or poll.
    fn next_tick(lan: &LanIoa) -> Option<u64> {
        [lan.next_deadline(), lan.next_poll()].into_iter().flatten().min()
    }

    #[test]
    fn a_quiet_line_is_looked_at_by_poll_and_flowing_traffic_by_deadline() {
        let (mut lan, wire) = port_with_wire();
        lan.tick(0);
        assert_eq!((lan.next_deadline(), lan.next_poll()), (None, Some(WIRE_POLL.value())), "quiet: a poll");
        wire.deliver(type_user_frame());
        let mut step = WIRE_POLL.value();
        assert_eq!(lan.tick(step).len(), 1);
        step += WIRE_POLL_ACTIVE.value();
        assert_eq!((lan.next_deadline(), lan.next_poll()), (Some(step), None), "frames flow: a deadline, sooner");
        // WIRE_ACTIVE_GRACE looks that find nothing, and it is quiet again.
        for _ in 0..WIRE_ACTIVE_GRACE.value() {
            assert_eq!(lan.next_deadline(), Some(step));
            lan.tick(step);
            step += WIRE_POLL_ACTIVE.value();
        }
        let last = step - WIRE_POLL_ACTIVE.value();
        assert_eq!((lan.next_deadline(), lan.next_poll()), (None, Some(last + WIRE_POLL.value())));
        // A frame the port sends makes the next look soon: an answer is likely.
        let block = unit_data_entry(0xE2C1_D700, [0xff; 6], 30, 30);
        let mut data = vec![0x08, 0x06];
        data.extend_from_slice(&[0x11; 28]);
        let mut cmd = crate::testing::fake_command(UNIT_DATA_SEND, &block, &data, ServiceSelector::new(0x20, 0x20));
        cmd.step = last + 5;
        lan.send_unit_data(&cmd);
        assert_eq!(lan.next_deadline(), Some(last + 5 + WIRE_POLL_ACTIVE.value()));
        // The looks while frames flowed are counted apart from the quiet ones.
        assert!(lan.looks_active >= WIRE_ACTIVE_GRACE.value() as u64 && lan.looks > lan.looks_active);
    }

    #[test]
    fn a_deep_queue_is_taken_faster_than_one_burst_a_poll_but_never_past_the_backlog() {
        // 1000 frames wait on the wire; the guest takes every record at once (backlog 0 at each
        // tick).  The port is ticked whenever it asks to be.
        let (mut lan, wire) = port_with_wire();
        let n = 1000usize;
        for _ in 0..n {
            wire.deliver(type_user_frame());
        }
        let (mut step, mut taken) = (0u64, 0usize);
        while step <= 100_000 {
            lan.inbound_queued(0);
            let got = lan.tick(step).len();
            assert!(got <= WIRE_BACKLOG_MAX.value(), "one look never queues more than the backlog allows");
            taken += got;
            step = next_tick(&lan).unwrap();
        }
        // One burst a poll would have taken WIRE_BURST every WIRE_POLL in these ticks: far fewer.
        let one_burst_a_poll = WIRE_BURST.value() * (100_000 / WIRE_POLL.value() as usize + 1);
        assert!(one_burst_a_poll < n);
        assert_eq!(taken, n, "all {n} taken within 100,000 ticks, where one burst a poll takes {one_burst_a_poll}");
        // A backlog near the bound takes only what fits; at the bound, nothing: the frames
        // stay in the host's queue.
        let (mut lan, wire) = port_with_wire();
        for _ in 0..10 {
            wire.deliver(type_user_frame());
        }
        lan.inbound_queued(WIRE_BACKLOG_MAX.value() - 2);
        assert_eq!(lan.tick(0).len(), 2);
        lan.inbound_queued(WIRE_BACKLOG_MAX.value());
        assert_eq!(lan.tick(WIRE_POLL_ACTIVE.value()).len(), 0);
        assert_eq!(wire.inbound.borrow().len(), 8);
        assert!(lan.next_deadline().is_some(), "still active: frames are waiting");
    }

    /// A test wire that says when frames arrive.
    struct WakingWire(solstice_devices::FakePort);
    impl EthernetPort for WakingWire {
        fn send(&mut self, frame: &[u8]) -> Result<(), String> {
            self.0.send(frame)
        }
        fn recv(&mut self) -> Option<Vec<u8>> {
            self.0.recv()
        }
        fn describe(&self) -> String {
            "a waking test wire".into()
        }
        fn wakes(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_quiet_waking_wire_is_not_looked_at_on_a_timer_but_at_every_tick() {
        let (mut lan, _) = port_with_wire();
        let wire = solstice_devices::FakePort::new();
        lan.wire = Some(Box::new(WakingWire(wire.clone())));
        lan.tick(0);
        assert_eq!((lan.next_deadline(), lan.next_poll()), (None, None), "no timer while quiet");
        // The wire woke the machine, which ticks the bus at some step: the port looks.
        wire.deliver(type_user_frame());
        assert_eq!(lan.tick(7).len(), 1);
        assert_eq!(lan.next_deadline(), Some(7 + WIRE_POLL_ACTIVE.value()), "frames flow: looked at on a timer again");
        let mut step = 7;
        for _ in 0..WIRE_ACTIVE_GRACE.value() {
            step += WIRE_POLL_ACTIVE.value();
            lan.tick(step);
        }
        assert_eq!((lan.next_deadline(), lan.next_poll()), (None, None), "quiet again");
    }

    #[test]
    fn a_frame_on_a_waking_wire_is_taken_at_the_next_tick_whatever_the_declared_clock_rate() {
        // A quarter, the reference and four times it: the rate scales the timers, never the
        // wake -- a quiet waking wire is looked at on the tick the frame's wake brings.
        for rate in [REFERENCE_RATE.value() / 4, REFERENCE_RATE.value(), REFERENCE_RATE.value() * 4] {
            let (lan, _) = port_with_wire();
            let mut lan = lan.with_clock_rate(rate);
            let wire = solstice_devices::FakePort::new();
            lan.wire = Some(Box::new(WakingWire(wire.clone())));
            lan.tick(0);
            assert_eq!((lan.next_deadline(), lan.next_poll()), (None, None), "{rate}: no timer while quiet");
            wire.deliver(type_user_frame());
            assert_eq!(lan.tick(1).len(), 1, "{rate}: taken at the first tick after it arrived");
            // Flowing: the next look is WIRE_POLL_ACTIVE of the reference's time, in this rate's ticks.
            let soon = 1 + WIRE_POLL_ACTIVE.value() * rate / REFERENCE_RATE.value();
            assert_eq!(lan.next_deadline(), Some(soon), "{rate}");
            wire.deliver(type_user_frame());
            assert_eq!(lan.tick(soon).len(), 1, "{rate}: taken at that look");
        }
    }

    #[test]
    fn a_line_up_and_quiet_leaves_the_bus_not_busy() {
        let (mut b, port, llc, _) = line_up();
        let wire = solstice_devices::FakePort::new();
        port.borrow_mut().wire = Some(Box::new(wire.clone()));
        open_type_user(&mut b, llc);
        for i in 0..64u64 {
            b.mem.place(crate::testing::RING + i * 0x40, &[solstice_bus::ring::FREE]);
        }
        // Past the owed statuses, and past WIRE_ACTIVE_GRACE quiet looks.
        let mut step = b.step + 1_000_000;
        for _ in 0..(WIRE_ACTIVE_GRACE.value() + 4) {
            b.bus.tick(step, &mut b.mem, &mut b.sink);
            for i in 0..64u64 {
                b.mem.place(crate::testing::RING + i * 0x40, &[solstice_bus::ring::FREE]);
            }
            step = b.bus.next_deadline().unwrap().max(step + 1);
        }
        assert!(port.borrow().busy_reasons().iter().any(|r| r.contains("SAPs open")));
        assert!(b.bus.next_deadline().is_some(), "the wire is still looked at");
        assert!(!b.bus.busy(step, 0), "but a quiet line does not keep the bus busy");
        // A frame arrives: the look that takes it makes the port active, and the bus busy.
        wire.deliver(type_user_frame());
        b.bus.tick(step, &mut b.mem, &mut b.sink);
        assert!(b.bus.busy(step, 0));
    }

    #[test]
    fn a_frame_longer_than_the_adapter_takes_is_dropped_and_counted_never_composed() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        // For the type user, and an IPv4 datagram for the system: both one byte too long.
        let mut long = type_user_frame();
        long.resize(MAX_FRAME + 1, 0x11);
        wire.deliver(long.clone());
        let mut ip = vec![0x45, 0, 0x05, 0xdd, 0, 1, 0, 0, 64, 17, 0, 0, 10, 99, 0, 1, 10, 99, 0, 2];
        ip.resize(MAX_FRAME + 1 - 14, 0);
        wire.deliver(ipv4_frame(&ip));
        // And one a TAP interface could hand over whole: 64 KB.
        let mut huge = type_user_frame();
        huge.resize(65_536, 0x11);
        wire.deliver(huge);
        assert!(lan.tick(1).is_empty(), "nothing goes up");
        assert_eq!((lan.frames_in, lan.frames_dropped), (0, 3));
        assert_eq!(lan.notes.lines().filter(|l| l.contains("longer than the adapter's 1514")).count(), 3);
        // The paths below the look refuse one too.
        assert!(lan.receive(&long).is_none());
        let mut dgram = ip.clone();
        dgram.push(0);
        assert!(matches!(lan.ip_assist_ip(IpFraming::EthernetII, false, &dgram), Taken::Dropped(Some(_))));
        // The longest the adapter takes goes up, and fits its page.
        long.truncate(MAX_FRAME);
        wire.deliver(long);
        let out = lan.tick(1 + WIRE_POLL.value());
        assert_eq!(out.len(), 1);
        assert!(out[0].buffer.len() <= solstice_bus::iommu::PAGE_LEN);
    }

    /// A wire whose reader has ended.
    struct EndedWire;
    impl EthernetPort for EndedWire {
        fn send(&mut self, _frame: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn recv(&mut self) -> Option<Vec<u8>> {
            None
        }
        fn describe(&self) -> String {
            "tap test0".into()
        }
        fn ended(&self) -> Option<String> {
            Some("end of file".into())
        }
    }

    #[test]
    fn the_wires_end_is_noted_once_and_reported() {
        let (mut lan, _) = port_with_wire();
        lan.wire = Some(Box::new(EndedWire));
        lan.tick(5);
        lan.tick(5 + WIRE_POLL.value());
        let ended: Vec<&str> = lan.notes.lines().filter(|l| l.contains("the wire's reader ended")).collect();
        assert_eq!(ended, ["LAN| ! step 5 the wire's reader ended: end of file: no frame arrives from it now (tap test0)"]);
        assert!(lan.report().contains(&("wire_ended", 1)));
        assert_eq!(lan.wire_description(), "tap test0; its reader ended: end of file");
    }
    #[test]
    fn a_reader_that_ended_after_the_last_tick_still_shows_in_the_report() {
        let (mut lan, _) = port_with_wire();
        lan.tick(5);
        assert!(lan.report().contains(&("wire_ended", 0)));
        // The reader dies; no tick follows before the end-of-run report.
        lan.wire = Some(Box::new(EndedWire));
        assert!(lan.report().contains(&("wire_ended", 1)));
        assert_eq!(lan.wire_description(), "tap test0; its reader ended: end of file");
        assert!(!lan.notes.lines().any(|l| l.contains("reader ended")), "no tick noted it");
    }
    #[test]
    fn the_ports_discards_are_frames_undelivered_while_the_line_is_up_not_those_thrown_away_while_off() {
        let (mut lan, wire) = port_with_wire();
        // Up: a frame for a SAP that is not open, a runt and one too long -- undelivered.
        let mut llc = DEFAULT_MAC.value().to_vec();
        llc.extend_from_slice(&[2, 0, 0, 0, 0, 1, 0x00, 0x03, 0x42, 0x42, 0x03]);
        llc.resize(60, 0);
        wire.deliver(llc);
        wire.deliver(vec![0xff; 10]);
        let mut long = type_user_frame();
        long.resize(MAX_FRAME + 1, 0);
        wire.deliver(long);
        // Another station's is not the port's to deliver.
        let mut other = vec![0x02, 0, 0, 0, 0, 9];
        other.extend_from_slice(&type_user_frame()[6..]);
        wire.deliver(other);
        lan.tick(1);
        assert_eq!((lan.rx_undelivered, lan.frames_ignored), (3, 1));
        // Off: thrown away, counted apart.
        lan.saps.clear();
        wire.deliver(type_user_frame());
        lan.tick(2);
        assert_eq!((lan.rx_undelivered, lan.frames_discarded), (3, 1));
    }

    #[test]
    fn a_look_is_counted_only_when_it_asks_the_wire() {
        let (mut lan, _) = port_with_wire();
        lan.inbound_queued(WIRE_BACKLOG_MAX.value());
        lan.tick(0);
        assert_eq!(lan.looks, 0, "a backlog at its bound asks the wire nothing");
        lan.inbound_queued(0);
        lan.tick(WIRE_POLL_ACTIVE.value());
        assert_eq!(lan.looks, 1);
    }
}
