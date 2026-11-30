//! Main window of the desktop: menu, toolbar, editor, messages and status bar (Emu8086 style).

use egui::{RichText, Ui};

use rustemu_session::Arch;
use rustemu_ui::app::{App, PendingAction, RunMode};
use rustemu_ui::tools::Tool;

pub fn main_ui(app: &mut App, ui: &mut Ui) {
    // Exercise checks use private sessions and are advanced by the shared windows pass below.
    let ctx = ui.ctx().clone();
    // Set again by the screen window when it is shown and focused (read by next frame's shortcuts).
    app.screen.focused = false;
    egui::Panel::top("menu").show(ui, |ui| menu_bar(app, ui));
    egui::Panel::top("toolbar").show(ui, |ui| toolbar(app, ui));
    egui::Panel::bottom("status").show(ui, |ui| status_bar(app, ui));
    egui::Panel::bottom("messages").resizable(true).default_size(110.0).show(ui, |ui| messages(app, ui));
    if app.editor.find.open {
        egui::Panel::top("findbar").show(ui, |ui| rustemu_ui::find::find_bar(app, ui));
    }
    if app.panels() {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(ui.visuals().faint_bg_color))
            .show(ui, |ui| rustemu_ui::workspace::panels_ui(app, ui, &mut crate::emulator::Desktop));
    } else {
        egui::CentralPanel::default().show(ui, |ui| rustemu_ui::editor::editor(app, ui));
    }

    rustemu_ui::windows(app, &ctx, &mut crate::emulator::Desktop);
}

fn menu_bar(app: &mut App, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    egui::MenuBar::new().ui(ui, |ui| {
        ui.menu_button("File", |ui| {
            if ui.button("New…                 ⌘N").clicked() {
                app.guarded(PendingAction::New);
            }
            if ui.button("Open…                ⌘O").clicked() {
                app.guarded(PendingAction::Open(None));
            }
            ui.menu_button("Examples", |ui| examples_menu(app, ui));
            ui.menu_button("Recent files", |ui| {
                if app.front.browser {
                    // The browser: the programs saved in it.
                    let names = app.recent_programs();
                    if names.is_empty() {
                        ui.weak("(empty)");
                    }
                    for name in names.into_iter().take(10) {
                        if ui.button(&name).clicked() {
                            app.guarded(PendingAction::Program(name));
                        }
                    }
                    return;
                }
                if app.settings.recent.is_empty() {
                    ui.weak("(empty)");
                }
                for p in app.settings.recent.clone() {
                    if ui.button(p.display().to_string()).clicked() {
                        app.guarded(PendingAction::Open(Some(p)));
                    }
                }
            });
            ui.separator();
            if ui.button("Save                 ⌘S").on_hover_text("Save to its file, or keep a draft in this browser; use Export project for portable includes and input").clicked() {
                app.save();
            }
            if ui.button("Save as…             ⇧⌘S").clicked() {
                app.save_as();
            }
            if app.front.browser
                && ui.button("Download").on_hover_text("Save the program as a file on the computer").clicked()
            {
                app.download_source();
            }
            if ui.button("Share link…").on_hover_text("A link that opens this program in the web version").clicked() {
                app.dialogs.share = Some(rustemu_ui::share::ShareDialog::new(false));
            }
            if ui.button("Export project (.remu)…").on_hover_text("Sources, includes, architecture settings and prepared input").clicked() {
                app.dialogs.share = Some(rustemu_ui::share::ShareDialog::new(false));
            }
            if ui.button("Save compiled file   ⌘B").clicked() {
                app.compile();
            }
            ui.separator();
            if ui.button("Quit                 ⌘Q").clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
        ui.menu_button("Edit", |ui| {
            use rustemu_ui::editcmd as ed;
            if ui.button("Undo                 ⌘Z").clicked() {
                app.editor.pending_undo = Some(true);
            }
            if ui.button("Redo                 ⇧⌘Z").clicked() {
                app.editor.pending_undo = Some(false);
            }
            ui.separator();
            if ui.button("Cut                  ⌘X").clicked() {
                ed::cut(app, &ctx);
            }
            if ui.button("Copy                 ⌘C").clicked() {
                ed::copy(app, &ctx);
            }
            if ui.button("Paste                ⌘V").clicked() {
                ed::paste(app);
            }
            if ui.button("Select all           ⌘A").clicked() {
                ed::select_all(app);
            }
            ui.separator();
            if ui.button("Find…                ⌘F").clicked() {
                app.editor.find.open = true;
                app.editor.find.focus = true;
            }
            if ui.button("Find next            F3").clicked() {
                rustemu_ui::find::find_next(app, false);
            }
            if ui.button("Find previous        ⇧F3").clicked() {
                rustemu_ui::find::find_next(app, true);
            }
            if ui.button("Replace…             ⌃H").clicked() {
                app.editor.find.open = true;
                app.editor.find.focus = true;
            }
            if ui.button("Go to line…          ⌃G").clicked() {
                app.editor.find.goto_open = true;
            }
            ui.separator();
            if ui.button("Indent").clicked() {
                ed::indent(app);
            }
            if ui.button("Outdent").clicked() {
                ed::outdent(app);
            }
            if ui.button("Comment block        ⌃Q").clicked() {
                ed::comment(app);
            }
            if ui.button("Uncomment block      ⌃W").clicked() {
                ed::uncomment(app);
            }
            if ui.button("Lowercase            ⌃L").clicked() {
                ed::lowercase(app);
            }
            if ui.button("Uppercase            ⌃U").clicked() {
                ed::uppercase(app);
            }
        });
        ui.menu_button("Bookmarks", |ui| {
            use rustemu_ui::editcmd as ed;
            if ui.button("Toggle bookmark      ⌃F2").clicked() {
                ed::toggle_bookmark(app);
            }
            if ui.button("Next bookmark        F2").clicked() {
                ed::next_bookmark(app);
            }
            if ui.button("Previous bookmark    ⇧F2").clicked() {
                ed::prev_bookmark(app);
            }
            if ui.button("Clear all bookmarks").clicked() {
                app.editor.bookmarks.clear();
            }
            if !app.editor.bookmarks.is_empty() {
                ui.separator();
                for l in app.editor.bookmarks.clone() {
                    let text = app.doc.text.lines().nth(l as usize - 1).unwrap_or("").trim().to_string();
                    if ui.button(format!("{l}: {}", text.chars().take(40).collect::<String>())).clicked() {
                        app.editor.goto_line = Some(l);
                    }
                }
            }
        });
        ui.menu_button("Assembler", |ui| {
            if ui.button("Compile                     ⌘B").clicked() {
                app.compile();
            }
            if ui.button("Compile and emulate         F9").clicked() {
                app.emulate();
            }
            ui.separator();
            if ui.button("Listing").clicked() {
                app.windows[Tool::Listing] = true;
            }
            if ui.button("Symbol table").clicked() {
                app.windows[Tool::Symbols] = true;
            }
        });
        ui.menu_button("Emulator", |ui| emulator_menu(app, ui));
        ui.menu_button("Math", |ui| {
            if ui.button("Multi base calculator").clicked() {
                app.windows[Tool::Calculator] = true;
            }
            if ui.button("Base convertor").clicked() {
                app.windows[Tool::Converter] = true;
            }
        });
        if ui.button("ASCII Codes").clicked() {
            app.windows[Tool::Ascii] = !app.windows[Tool::Ascii];
        }
        ui.menu_button("Options", |ui| rustemu_ui::dialogs::options_menu(app, ui));
        ui.menu_button("Help", |ui| {
            use rustemu_ui::reference_ui::Tab;
            if app.arch() != Arch::I8086 {
                for (tab, label) in [
                    (Tab::Instructions, "MIPS instructions (F1)"),
                    (Tab::Syscalls, "System calls (syscall)"),
                    (Tab::Directives, "Assembler directives"),
                    (Tab::Registers, "Registers and memory"),
                ] {
                    if ui.button(label).clicked() {
                        app.reference.mips = true;
                        app.reference.show_tab(tab);
                    }
                }
                if ui.button("MARS documentation (web)").clicked() {
                    rustemu_ui::platform::open_url(rustemu_ui::app::MARS_URL);
                }
                ui.separator();
                if ui.button("About RustEmu8086").clicked() {
                    app.windows[Tool::About] = true;
                }
                return;
            }
            app.reference.mips = false;
            for (tab, label) in [
                (Tab::Instructions, "Instruction set (F1)"),
                (Tab::Interrupts, "BIOS and DOS interrupts"),
                (Tab::Directives, "Assembler directives"),
                (Tab::Nasm, "NASM syntax"),
                (Tab::Quick, "Quick reference"),
            ] {
                if ui.button(label).clicked() {
                    app.reference.show_tab(tab);
                }
            }
            if ui.button("emu8086.inc library").clicked() {
                app.windows[Tool::Library] = true;
            }
            ui.separator();
            if ui.button("About RustEmu8086").clicked() {
                app.windows[Tool::About] = true;
            }
        });
    });
}

fn examples_menu(app: &mut App, ui: &mut Ui) {
    rustemu_ui::examples_ui::examples_menu(app, ui, false);
}

fn emulator_menu(app: &mut App, ui: &mut Ui) {
    let loaded = app.loaded();
    if ui.button("Show emulator").clicked() {
        app.windows[Tool::Emulator] = true;
    }
    if ui.button("Reset window layout").clicked() {
        rustemu_ui::workspace::reset_layout(app, ui.ctx());
    }
    if ui.add_enabled(loaded, egui::Button::new("Run / Stop          F5")).clicked() {
        if app.run == RunMode::Paused { app.start_run() } else { app.stop() }
    }
    if ui.add_enabled(loaded, egui::Button::new("Single step         F8")).clicked() {
        app.single_step();
    }
    if ui.add_enabled(loaded, egui::Button::new("Step over           F10")).clicked() {
        app.step_over();
    }
    if ui.add_enabled(loaded, egui::Button::new("Step out            ⇧F11")).clicked() {
        app.step_out();
    }
    if ui.add_enabled(loaded, egui::Button::new("Step back           ⇧F8")).clicked() {
        app.step_back();
    }
    if ui.button("Run to cursor       F4").clicked() {
        app.run_to_cursor();
    }
    if ui.button("Toggle breakpoint   ⌘F8").clicked() {
        app.toggle_breakpoint_at_cursor();
    }
    if ui.button("Breakpoints…").clicked() {
        app.windows[Tool::Breakpoints] = true;
    }
    if ui.button("Stop on condition…").clicked() {
        app.windows[Tool::StopCondition] = true;
    }
    if ui.add_enabled(loaded, egui::Button::new("Reload")).clicked() {
        app.reload();
    }
    ui.separator();
    if app.arch() == Arch::I8086 {
        if ui.button("Load executable…").clicked() {
            app.open_dialog();
        }
        if ui.button("Set command line parameters…").clicked() {
            app.dialogs.cmdline = Some(app.session.command_line.clone());
        }
        ui.menu_button("Virtual drive", |ui| rustemu_ui::drive_ui::virtual_drive_menu(app, ui));
        ui.menu_button("Virtual devices", |ui| {
            crate::emulator::virtual_devices_menu(app, ui);
        });
    }
    ui.menu_button("Windows", |ui| {
        for (tool, name) in [
            (Tool::Emulator, "Emulator"),
            (Tool::Screen, "Screen"),
            (Tool::RunIo, "Run I/O"),
            (Tool::MmioDisplay, "Keyboard and Display MMIO"),
            (Tool::Bitmap, "Bitmap Display"),
            (Tool::DigitalLab, "Digital Lab Sim"),
            (Tool::Source, "Source"),
            (Tool::Memory, "Memory"),
            (Tool::Stack, "Stack"),
            (Tool::Flags, "Flags"),
            (Tool::Vars, "Variables"),
            (Tool::Symbols, "Symbol table"),
            (Tool::Listing, "Listing"),
            (Tool::Log, "Log"),
            (Tool::Devices, "Virtual devices"),
            (Tool::Console, "Debug console"),
            (Tool::Breakpoints, "Breakpoints"),
            (Tool::Watch, "Watch"),
            (Tool::CallStack, "Call stack"),
            (Tool::Trace, "Interrupts & ports"),
            (Tool::Alu, "ALU"),
            (Tool::LastStep, "Last step"),
            (Tool::Fpu, "FPU"),
        ] {
            if tool.available(app) {
                ui.checkbox(&mut app.windows[tool], name);
            }
        }
    });
    if ui.button("Clear all breakpoints").clicked() {
        app.debugger.bp_lines.clear();
        app.debugger.bp_addr.clear();
        app.session.target.breakpoints_mut().clear();
    }
}

/// The processor selector: each processor has its own workspace (file, breakpoints, emulator,
/// windows); switching pauses the program and keeps everything of the other.
pub fn arch_selector(app: &mut App, ui: &mut Ui) {
    let current = app.arch();
    let mut chosen = current;
    egui::ComboBox::from_id_salt("arch")
        .selected_text(RichText::new(current.title()).strong())
        .show_ui(ui, |ui| {
            for a in Arch::ALL {
                ui.selectable_value(&mut chosen, a, a.title());
            }
        })
        .response
        .on_hover_text("The processor: each has its own file, breakpoints and emulator; switching keeps the other's");
    if chosen != current {
        app.switch_arch(chosen);
    }
}

fn toolbar(app: &mut App, ui: &mut Ui) {
    rustemu_ui::learning::entry_ui(app, ui);
    ui.horizontal(|ui| {
        arch_selector(app, ui);
        ui.separator();
        if ui.button("🗋 new").on_hover_text("New file from a template (⌘N)").clicked() {
            app.guarded(PendingAction::New);
        }
        if ui.button("📂 open").on_hover_text("⌘O").clicked() {
            app.guarded(PendingAction::Open(None));
        }
        ui.menu_button("📚 examples", |ui| examples_menu(app, ui));
        if ui.button("💾 save").on_hover_text("⌘S").clicked() {
            app.save();
        }
        if ui.button("🔗 share").on_hover_text("A link that opens this program in the web version").clicked() {
            app.dialogs.share = Some(rustemu_ui::share::ShareDialog::new(false));
        }
        ui.separator();
        if ui.button("⚙ compile").on_hover_text("Assemble and write the executable (⌘B)").clicked() {
            app.compile();
        }
        if ui
            .button(RichText::new("▶ emulate").strong())
            .on_hover_text("Assemble and load into the emulator (F9)")
            .clicked()
        {
            app.emulate();
        }
        ui.separator();
        if ui.button("🔣 calculator").on_hover_text("Multi base calculator").clicked() {
            app.windows[Tool::Calculator] = !app.windows[Tool::Calculator];
        }
        if ui.button("🔢 convertor").on_hover_text("Base convertor").clicked() {
            app.windows[Tool::Converter] = !app.windows[Tool::Converter];
        }
        if ui.button("🔧 options").clicked() {
            app.dialogs.options = !app.dialogs.options;
        }
        let hint = match app.arch() {
            Arch::I8086 => "Instructions, interrupts, directives (F1)",
            Arch::Mips32 => "Instructions, system calls, directives, registers (F1)",
        };
        if ui.button("❓ help").on_hover_text(hint).clicked() {
            app.reference.mips = app.arch() == Arch::Mips32;
            app.windows[Tool::Reference] = !app.windows[Tool::Reference];
        }
        if ui.button("ℹ about").clicked() {
            app.windows[Tool::About] = !app.windows[Tool::About];
        }
    });
}

fn status_bar(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        app.build_status_ui(ui);
        let dirty = if app.dirty() { " •" } else { "" };
        ui.label(RichText::new(format!("{}{dirty}", app.file_name())).strong());
        ui.separator();
        ui.label(format!("line {}", app.editor.cursor_line));
        ui.separator();
        let color = if app.status.starts_with("Error") || app.status.contains("failed") {
            rustemu_ui::colors::error(ui)
        } else if app.run != RunMode::Paused {
            rustemu_ui::colors::ok(ui)
        } else {
            ui.visuals().text_color()
        };
        ui.colored_label(color, &app.status);
    });
}

fn messages(app: &mut App, ui: &mut Ui) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
        if app.build.messages.is_empty() {
            ui.weak(match app.arch() {
                Arch::I8086 => {
                    "Press “emulate” (F9) to assemble and run the program, or “compile” (⌘B) to build an executable."
                }
                // MIPS programs have no executable file, as in MARS: compile only checks them.
                Arch::Mips32 => "Press “emulate” (F9) to assemble and run the program, or “compile” (⌘B) to check it.",
            });
        }
        let mut jump = None;
        for (i, m) in app.build.messages.iter().enumerate() {
            let color = if m.error { rustemu_ui::colors::error(ui) } else { ui.visuals().text_color() };
            let r =
                ui.add(egui::Label::new(RichText::new(&m.text).monospace().color(color)).sense(egui::Sense::click()));
            if m.loc.is_some() {
                if r.clicked() {
                    jump = Some(i);
                }
                r.on_hover_text("click to go to the line");
            }
        }
        if let Some(i) = jump {
            app.jump_to_message(i);
        }
    });
}
