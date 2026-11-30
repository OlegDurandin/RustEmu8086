//! The "interrupts & ports" window (8086): the trace of the machine ([`rustemu_core::trace`]) —
//! every `INT nn` with its registers and what the BIOS answered, `IN`/`OUT`, hardware IRQs — as
//! a log or as counters, and breakpoints on an interrupt (vector, AH) or a port.

use egui::{RichText, Ui};
use rustemu_core::trace::{IntBreak, TraceEntry, TraceKind};

use crate::app::App;

/// What the window shows and the breakpoint being typed.
pub struct TraceView {
    /// The counters instead of the log.
    pub counts: bool,
    /// Show `INT nn` in the log.
    pub ints: bool,
    /// Show `IN`/`OUT`.
    pub ports: bool,
    /// Show hardware IRQs.
    pub irqs: bool,
    /// Typed vector of a new interrupt breakpoint (hex).
    pub int_text: String,
    /// Typed AH of it (hex; empty: any function).
    pub ah_text: String,
    /// Typed port of a new port breakpoint (hex).
    pub port_text: String,
}

impl Default for TraceView {
    fn default() -> Self {
        TraceView {
            counts: false,
            ints: true,
            ports: true,
            irqs: false,
            int_text: String::new(),
            ah_text: String::new(),
            port_text: String::new(),
        }
    }
}

/// Rows of the log shown at most (the newest).
const SHOWN: usize = 1000;

/// The title of a BIOS / DOS function from the reference ("Read sectors" for INT 13h AH=02h).
pub fn service_name(vector: u8, ah: u8) -> Option<&'static str> {
    let i = &crate::reference::INTERRUPTS[crate::reference::find_interrupt(vector)?];
    if i.selector != "AH" {
        return Some(i.title);
    }
    i.functions.iter().find(|f| f.code == ah as u16).map(|f| f.title)
}

/// One event as text: what, and the registers or value.
pub fn describe(e: &TraceEntry) -> String {
    let [ax, bx, cx, dx] = e.regs;
    match e.kind {
        TraceKind::Int { vector, ah, via_call, result } => {
            let name = service_name(vector, ah).map(|n| format!(" {n}")).unwrap_or_default();
            let call = if via_call { " (far call)" } else { "" };
            let res = match result {
                Some((ax, cf)) => format!("  → AX={ax:04X}{}", if cf { " CF=1" } else { "" }),
                None => String::new(),
            };
            format!("INT {vector:02X}h AH={ah:02X}h{name}{call}  AX={ax:04X} BX={bx:04X} CX={cx:04X} DX={dx:04X}{res}")
        }
        TraceKind::In { port, value, word } => format!("IN  {port:04X}h → {}", value_text(value, word)),
        TraceKind::Out { port, value, word } => format!("OUT {port:04X}h ← {}", value_text(value, word)),
        TraceKind::Irq { vector } => format!("IRQ → INT {vector:02X}h"),
    }
}

fn value_text(value: u16, word: bool) -> String {
    if word { format!("{value:04X}h") } else { format!("{:02X}h", value as u8) }
}

fn hex(text: &str, max: u32) -> Option<u32> {
    let t = text.trim().trim_end_matches(['h', 'H']);
    u32::from_str_radix(t, 16).ok().filter(|&v| v <= max)
}

/// The window's body.
pub fn trace_ui(app: &mut App, ui: &mut Ui) {
    let Some(m) = app.session.x86_mut() else {
        ui.weak("the trace is the 8086's");
        return;
    };
    let v = &mut app.trace_view;
    let t = &mut m.sys.trace;
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut t.enabled, "record").on_hover_text(
            "Record INT calls (with what the BIOS answered), port accesses and IRQs. \
             Recording slows the emulation down a little.",
        );
        if ui.button("clear").clicked() {
            t.clear();
        }
        ui.separator();
        ui.selectable_value(&mut v.counts, false, "log");
        ui.selectable_value(&mut v.counts, true, "counts");
        ui.separator();
        ui.checkbox(&mut v.ints, "INT");
        ui.checkbox(&mut v.ports, "ports");
        ui.checkbox(&mut v.irqs, "IRQ");
    });
    ui.weak(format!(
        "{} events recorded, the last {} kept",
        t.total,
        rustemu_core::trace::TRACE_ENTRIES.min(t.total as usize)
    ));
    breakpoints_ui(ui, v, t);
    ui.separator();
    let mono = egui::TextStyle::Monospace;
    let row_h = ui.text_style_height(&mono);
    if v.counts {
        let mut rows: Vec<(u64, String)> = Vec::new();
        if v.ints {
            for (&(vector, ah), &n) in &t.ints {
                let name = service_name(vector, ah).unwrap_or("");
                rows.push((n, format!("INT {vector:02X}h AH={ah:02X}h  {name}")));
            }
        }
        if v.ports {
            for (&(port, out), &n) in &t.ports {
                rows.push((n, format!("{} {port:04X}h", if out { "OUT" } else { "IN " })));
            }
        }
        if v.irqs {
            for (&vector, &n) in &t.irqs {
                rows.push((n, format!("IRQ → INT {vector:02X}h")));
            }
        }
        rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, row_h, rows.len(), |ui, range| {
            for (n, text) in &rows[range] {
                ui.label(RichText::new(format!("{n:>9}  {text}")).monospace());
            }
        });
        return;
    }
    let shown: Vec<&TraceEntry> = t
        .entries()
        .rev()
        .filter(|e| match e.kind {
            TraceKind::Int { .. } => v.ints,
            TraceKind::In { .. } | TraceKind::Out { .. } => v.ports,
            TraceKind::Irq { .. } => v.irqs,
        })
        .take(SHOWN)
        .collect();
    let mut add: Option<Breakpoint> = None;
    egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, row_h, shown.len(), |ui, range| {
        for e in &shown[range] {
            let text = format!("{:>10}  {:04X}:{:04X}  {}", e.instruction, e.cs, e.ip, describe(e));
            let r = ui.add(egui::Label::new(RichText::new(text).monospace()).sense(egui::Sense::click()));
            r.context_menu(|ui| match e.kind {
                TraceKind::Int { vector, ah, .. } => {
                    if ui.button(format!("break on INT {vector:02X}h AH={ah:02X}h")).clicked() {
                        add = Some(Breakpoint::Int(IntBreak { vector, ah: Some(ah) }));
                        ui.close();
                    }
                    if ui.button(format!("break on every INT {vector:02X}h")).clicked() {
                        add = Some(Breakpoint::Int(IntBreak { vector, ah: None }));
                        ui.close();
                    }
                }
                TraceKind::In { port, .. } | TraceKind::Out { port, .. } => {
                    if ui.button(format!("break on port {port:04X}h")).clicked() {
                        add = Some(Breakpoint::Port(port));
                        ui.close();
                    }
                }
                TraceKind::Irq { .. } => {
                    ui.weak("hardware interrupt");
                }
            });
        }
    });
    match add {
        Some(Breakpoint::Int(b)) if !t.int_breaks.contains(&b) => t.int_breaks.push(b),
        Some(Breakpoint::Port(p)) if !t.port_breaks.contains(&p) => t.port_breaks.push(p),
        _ => {}
    }
}

enum Breakpoint {
    Int(IntBreak),
    Port(u16),
}

/// The breakpoints: stop before `INT nn` (with AH), after `IN`/`OUT` of a port.
fn breakpoints_ui(ui: &mut Ui, v: &mut TraceView, t: &mut rustemu_core::trace::Trace) {
    egui::CollapsingHeader::new(format!("breakpoints ({})", t.int_breaks.len() + t.port_breaks.len()))
        .id_salt("trace_breakpoints")
        .default_open(true)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("INT");
                ui.add(egui::TextEdit::singleline(&mut v.int_text).desired_width(28.0).hint_text("13"));
                ui.label("AH");
                ui.add(egui::TextEdit::singleline(&mut v.ah_text).desired_width(28.0).hint_text("any"));
                let vector = hex(&v.int_text, 0xFF);
                let ah = if v.ah_text.trim().is_empty() { Some(None) } else { hex(&v.ah_text, 0xFF).map(Some) };
                if ui
                    .add_enabled(vector.is_some() && ah.is_some(), egui::Button::new("add"))
                    .on_hover_text("stop before this interrupt is called (hexadecimal; AH empty: any function)")
                    .clicked()
                    && let (Some(vector), Some(ah)) = (vector, ah)
                {
                    let b = IntBreak { vector: vector as u8, ah: ah.map(|a| a as u8) };
                    if !t.int_breaks.contains(&b) {
                        t.int_breaks.push(b);
                    }
                }
                ui.separator();
                ui.label("port");
                ui.add(egui::TextEdit::singleline(&mut v.port_text).desired_width(40.0).hint_text("60"));
                let port = hex(&v.port_text, 0xFFFF);
                if ui
                    .add_enabled(port.is_some(), egui::Button::new("add"))
                    .on_hover_text("stop after IN or OUT of this port (hexadecimal)")
                    .clicked()
                    && let Some(p) = port
                    && !t.port_breaks.contains(&(p as u16))
                {
                    t.port_breaks.push(p as u16);
                }
            });
            let mut remove_int = None;
            let mut remove_port = None;
            for (i, b) in t.int_breaks.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("✕").clicked() {
                        remove_int = Some(i);
                    }
                    let ah = b.ah.map(|a| format!(" AH={a:02X}h")).unwrap_or_else(|| " (any AH)".into());
                    let name = b.ah.and_then(|a| service_name(b.vector, a)).unwrap_or("");
                    ui.monospace(format!("before INT {:02X}h{ah}  {name}", b.vector));
                });
            }
            for (i, p) in t.port_breaks.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("✕").clicked() {
                        remove_port = Some(i);
                    }
                    ui.monospace(format!("after IN/OUT of port {p:04X}h"));
                });
            }
            if let Some(i) = remove_int {
                t.int_breaks.remove(i);
            }
            if let Some(i) = remove_port {
                t.port_breaks.remove(i);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_read_like_the_reference() {
        assert_eq!(service_name(0x13, 0x02), Some("Read sectors"));
        let e = TraceEntry {
            instruction: 5,
            cs: 0,
            ip: 0x7C10,
            kind: TraceKind::Int { vector: 0x13, ah: 2, via_call: false, result: Some((0x0001, false)) },
            regs: [0x0201, 0x0500, 0x0002, 0x0000],
            ds_es: [0; 2],
        };
        assert_eq!(describe(&e), "INT 13h AH=02h Read sectors  AX=0201 BX=0500 CX=0002 DX=0000  → AX=0001");
        assert_eq!(hex("3Dh", 0xFF), Some(0x3D));
        assert_eq!(hex("100", 0xFF), None);
    }
}
