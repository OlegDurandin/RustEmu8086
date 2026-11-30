//! The interrupt and port trace of the 8086 machine: what a program or an operating system asks
//! the BIOS and the hardware, in order — `INT nn` with the registers and, for the BIOS services,
//! what they answered; `IN`/`OUT` with the value; hardware IRQs. Plus breakpoints on an interrupt
//! (vector, AH) and on a port.
//!
//! Off by default: recording costs a look at each instruction. The log keeps the last
//! [`TRACE_ENTRIES`] events; the counters count all of them.

use std::collections::{BTreeMap, VecDeque};

/// Events the log keeps (older ones are dropped, the counters keep counting).
pub const TRACE_ENTRIES: usize = 5000;

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceKind {
    /// `INT n` (also INT3 and INTO), or a BIOS service reached by a far call (an OS chaining to
    /// the old vector: `via_call`). `result`: AX and CF after a BIOS service returned.
    Int {
        /// Interrupt vector.
        vector: u8,
        /// AH at the call (the function of most services).
        ah: u8,
        /// The BIOS service was entered by a far call, not by an INT instruction.
        via_call: bool,
        /// AX and the carry flag when the BIOS service returned (`None`: not a BIOS service, or
        /// it has not returned yet).
        result: Option<(u16, bool)>,
    },
    /// `IN` from a port: the value read.
    In {
        /// Port number.
        port: u16,
        /// Value read (a byte, or a word when `word`).
        value: u16,
        /// `IN AX` (a word).
        word: bool,
    },
    /// `OUT` to a port.
    Out {
        /// Port number.
        port: u16,
        /// Value written (a byte, or a word when `word`).
        value: u16,
        /// `OUT ..., AX` (a word).
        word: bool,
    },
    /// A hardware interrupt the CPU accepted.
    Irq {
        /// Its vector (IRQ0 of a PC is 08h).
        vector: u8,
    },
}

/// One event with where it happened and the main registers then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceEntry {
    /// Instructions executed before it (the machine's counter).
    pub instruction: u64,
    /// CS:IP of the instruction (for an IRQ: of the interrupted one; for a far call: the
    /// caller's return address).
    pub cs: u16,
    /// See `cs`.
    pub ip: u16,
    /// What happened.
    pub kind: TraceKind,
    /// AX, BX, CX, DX at that moment.
    pub regs: [u16; 4],
    /// DS and ES at that moment.
    pub ds_es: [u16; 2],
}

impl TraceEntry {
    /// A placeholder (an IRQ 0 at 0000:0000) before the first instruction.
    pub(crate) const EMPTY: TraceEntry =
        TraceEntry { instruction: 0, cs: 0, ip: 0, kind: TraceKind::Irq { vector: 0 }, regs: [0; 4], ds_es: [0; 2] };
}

/// A breakpoint on an interrupt: stop before `INT vector` (with AH = `ah`, when given).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntBreak {
    /// Interrupt vector.
    pub vector: u8,
    /// AH (the function), or any.
    pub ah: Option<u8>,
}

/// The log, the counters and the breakpoints.
#[derive(Debug, Clone, Default)]
pub struct Trace {
    /// Record events (the breakpoints work either way).
    pub enabled: bool,
    entries: VecDeque<TraceEntry>,
    /// Events recorded since the last [`Trace::clear`] (the log keeps the last ones).
    pub total: u64,
    /// Calls by (vector, AH).
    pub ints: BTreeMap<(u8, u8), u64>,
    /// Accesses by (port, is OUT).
    pub ports: BTreeMap<(u16, bool), u64>,
    /// Accepted hardware interrupts by vector.
    pub irqs: BTreeMap<u8, u64>,
    /// Stop before these interrupts.
    pub int_breaks: Vec<IntBreak>,
    /// Stop after an `IN` or `OUT` of these ports.
    pub port_breaks: Vec<u16>,
    /// A port breakpoint was hit by the last instruction.
    pub(crate) port_hit: Option<(u16, bool)>,
}

impl Trace {
    /// The kept events, the oldest first.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = &TraceEntry> + ExactSizeIterator {
        self.entries.iter()
    }

    /// Forgets the log and the counters (not the breakpoints).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.total = 0;
        self.ints.clear();
        self.ports.clear();
        self.irqs.clear();
    }

    /// An interrupt breakpoint for `INT vector` with AH = `ah`.
    pub fn int_break(&self, vector: u8, ah: u8) -> Option<IntBreak> {
        self.int_breaks.iter().copied().find(|b| b.vector == vector && b.ah.is_none_or(|a| a == ah))
    }

    pub(crate) fn push(&mut self, e: TraceEntry) {
        if !self.enabled {
            return;
        }
        match e.kind {
            TraceKind::Int { vector, ah, .. } => *self.ints.entry((vector, ah)).or_default() += 1,
            TraceKind::In { port, .. } => *self.ports.entry((port, false)).or_default() += 1,
            TraceKind::Out { port, .. } => *self.ports.entry((port, true)).or_default() += 1,
            TraceKind::Irq { vector } => *self.irqs.entry(vector).or_default() += 1,
        }
        self.total += 1;
        if self.entries.len() == TRACE_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back(e);
    }

    /// The BIOS service `vector` returned AX and CF: completes its pending call among the last
    /// events. Returns false when there is none (it was reached by a far call).
    pub(crate) fn complete(&mut self, vector: u8, ax: u16, cf: bool) -> bool {
        for e in self.entries.iter_mut().rev().take(16) {
            if let TraceKind::Int { vector: v, result: r @ None, .. } = &mut e.kind
                && *v == vector
            {
                *r = Some((ax, cf));
                return true;
            }
        }
        false
    }

    /// Recording or port breakpoints: port accesses must be reported.
    pub(crate) fn sees_ports(&self) -> bool {
        self.enabled || !self.port_breaks.is_empty()
    }

    /// A port access: recorded, and a port breakpoint noted.
    pub(crate) fn port(&mut self, port: u16, value: u16, word: bool, out: bool, at: TraceEntry) {
        if self.port_breaks.contains(&port) || (word && self.port_breaks.contains(&port.wrapping_add(1))) {
            self.port_hit = Some((port, out));
        }
        let kind = if out { TraceKind::Out { port, value, word } } else { TraceKind::In { port, value, word } };
        self.push(TraceEntry { kind, ..at });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(kind: TraceKind) -> TraceEntry {
        TraceEntry { instruction: 0, cs: 0, ip: 0, kind, regs: [0; 4], ds_es: [0; 2] }
    }

    #[test]
    fn log_is_bounded_and_counters_count_everything() {
        let mut t = Trace { enabled: true, ..Trace::default() };
        for i in 0..TRACE_ENTRIES + 10 {
            t.push(at(TraceKind::Out { port: 0x20, value: i as u16 & 0xFF, word: false }));
        }
        assert_eq!(t.entries().len(), TRACE_ENTRIES);
        assert_eq!((t.total, t.ports[&(0x20, true)]), (TRACE_ENTRIES as u64 + 10, TRACE_ENTRIES as u64 + 10));
        // A BIOS call completes with its result.
        t.push(at(TraceKind::Int { vector: 0x13, ah: 2, via_call: false, result: None }));
        assert!(t.complete(0x13, 0x0001, false));
        assert!(!t.complete(0x13, 0x0001, false));
        assert!(matches!(t.entries().last().unwrap().kind, TraceKind::Int { result: Some((1, false)), .. }));
        // Breakpoints: any function, or one AH.
        t.int_breaks = vec![IntBreak { vector: 0x21, ah: Some(0x4C) }, IntBreak { vector: 0x13, ah: None }];
        assert!(t.int_break(0x21, 0x4C).is_some() && t.int_break(0x21, 0x09).is_none());
        assert!(t.int_break(0x13, 0x08).is_some());
    }
}
