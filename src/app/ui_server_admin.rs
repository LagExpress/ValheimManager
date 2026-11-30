use super::ui::tr;
use super::*;
use crate::server_admin::{AccessLists, RemoteWorldEntry, ServerAdminAction};
use components::{badge, card, primary};

impl ModpackApp {
    pub(super) fn ui_server_admin(&mut self, ui: &mut Ui) {
        let language = self.language;
        let p = Palette::for_ui(ui);
        let running = self.any_server_op_running();

        card(
            ui,
            tr(
                language,
                "Server Connection & Save Path",
                "Conexión del Servidor y Ruta de Guardado",
            ),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(tr(language, "Active server:", "Servidor activo:"))
                            .small()
                            .strong(),
                    );
                    let current = self.sync.config.server_name.clone();
                    let mut chosen = None;
                    egui::ComboBox::from_id_salt("admin_server_select")
                        .width(220.0)
                        .selected_text(&current)
                        .show_ui(ui, |ui| {
                            ui.add_enabled_ui(!running, |ui| {
                                for server in &self.sync.config.servers {
                                    if ui
                                        .selectable_label(
                                            self.sync.config.active_server == Some(server.id),
                                            &server.config.server_name,
                                        )
                                        .clicked()
                                    {
                                        chosen = Some(server.id);
                                    }
                                }
                            });
                        });
                    if let Some(id) = chosen {
                        if let Err(err) = self.sync.config.select_server(id) {
                            self.status_message = Some((err, true));
                        } else {
                            self.server_admin.snapshot = None;
                            self.server_admin.dirty_lists = false;
                            self.server_backup
                                .refresh_local_backups(&self.sync.config.backup_dir);
                        }
                    }
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(tr(language, "Valheim save folder:", "Carpeta de guardado:"))
                            .small()
                            .strong(),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.sync.config.valheim_save_dir)
                            .desired_width(340.0),
                    );
                    if ui
                        .add_enabled(
                            !running,
                            egui::Button::new(tr(
                                language,
                                "Refresh from Server",
                                "Actualizar desde Servidor",
                            )),
                        )
                        .clicked()
                    {
                        self.start_admin_action(ServerAdminAction::Refresh, ui.ctx());
                    }
                    if self.server_admin.running {
                        ui.spinner();
                        if ui.button(tr(language, "Cancel", "Cancelar")).clicked() {
                            if let Some(cancel) = &self.server_admin.cancel {
                                cancel.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                });

                if let Some(progress) = &self.server_admin.progress {
                    ui.add(
                        egui::ProgressBar::new(
                            progress.current as f32 / progress.total.max(1) as f32,
                        )
                        .text(&progress.label),
                    );
                }
            },
        );

        if ui.available_width() >= components::SYNC_BREAKPOINT {
            ui.columns(2, |columns| {
                self.ui_admin_worlds_card(&mut columns[0], &p, running);
                self.ui_admin_lists_card(&mut columns[1], &p, running);
            });
        } else {
            self.ui_admin_worlds_card(ui, &p, running);
            self.ui_admin_lists_card(ui, &p, running);
        }

        card(
            ui,
            tr(language, "Server Manager Log", "Registro del Administrador"),
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("admin_log_scroll")
                    .min_scrolled_height(120.0)
                    .max_height(220.0)
                    .auto_shrink([false, true])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for entry in &self.server_admin.logs {
                            let color = match entry.level {
                                LogLevel::Info => p.info,
                                LogLevel::Success => p.success,
                                LogLevel::Warning => p.warning,
                                LogLevel::Error => p.danger,
                            };
                            ui.colored_label(color, &entry.message);
                        }
                    });
            },
        );
    }

    fn ui_admin_worlds_card(&mut self, ui: &mut Ui, p: &Palette, running: bool) {
        let language = self.language;
        card(
            ui,
            tr(
                language,
                "Worlds & Saves (worlds_local)",
                "Mundos y Guardados (worlds_local)",
            ),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (filter, label) in [
                        (WorldFilter::All, tr(language, "All", "Todos")),
                        (WorldFilter::Active, tr(language, "Worlds", "Mundos")),
                        (
                            WorldFilter::Backups,
                            tr(language, "Auto-Backups", "Auto-Copias"),
                        ),
                    ] {
                        if ui
                            .selectable_label(self.server_admin.world_filter == filter, label)
                            .clicked()
                        {
                            self.server_admin.world_filter = filter;
                        }
                    }
                    ui.separator();
                    if ui
                        .add_enabled(
                            !running,
                            egui::Button::new(tr(
                                language,
                                "Upload World Folder…",
                                "Subir Carpeta de Mundo…",
                            )),
                        )
                        .clicked()
                    {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            if let Some(name) = folder.file_name().and_then(|n| n.to_str()) {
                                self.queue_world_upload(folder.clone(), name.to_string(), ui.ctx());
                            }
                        }
                    }
                    if ui
                        .add_enabled(
                            !running,
                            egui::Button::new(tr(
                                language,
                                "Upload World ZIP / .db…",
                                "Subir ZIP / .db de Mundo…",
                            )),
                        )
                        .clicked()
                    {
                        if let Some(file) = rfd::FileDialog::new()
                            .add_filter("World", &["zip", "db", "fwl"])
                            .pick_file()
                        {
                            if let Some(stem) = file.file_stem().and_then(|n| n.to_str()) {
                                self.queue_world_upload(file.clone(), stem.to_string(), ui.ctx());
                            }
                        }
                    }
                });

                ui.add_space(6.0);
                let Some(snapshot) = self.server_admin.snapshot.clone() else {
                    ui.label(
                        RichText::new(tr(
                            language,
                            "Click 'Refresh from Server' to load remote worlds and saves.",
                            "Haz clic en 'Actualizar desde Servidor' para cargar los mundos remotos.",
                        ))
                        .weak(),
                    );
                    return;
                };

                let filtered: Vec<RemoteWorldEntry> = snapshot
                    .worlds
                    .into_iter()
                    .filter(|w| match self.server_admin.world_filter {
                        WorldFilter::All => true,
                        WorldFilter::Active => !w.is_backup,
                        WorldFilter::Backups => w.is_backup,
                    })
                    .collect();

                if filtered.is_empty() {
                    ui.label(
                        RichText::new(tr(
                            language,
                            "No worlds match the selected filter.",
                            "Ningún mundo coincide con el filtro.",
                        ))
                        .weak(),
                    );
                    return;
                }

                egui::ScrollArea::vertical()
                    .id_salt("admin_worlds_scroll")
                    .min_scrolled_height(240.0)
                    .max_height(460.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for world in filtered {
                            ui.group(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(&world.name).strong());
                                    if world.is_backup {
                                        badge(
                                            ui,
                                            tr(language, "Auto-Backup", "Auto-Copia"),
                                            p.warning,
                                        );
                                    } else {
                                        badge(ui, tr(language, "World", "Mundo"), p.info);
                                    }
                                    ui.label(
                                        RichText::new(format!(
                                            "{} files · {:.2} MB",
                                            world.file_count,
                                            world.total_bytes as f64 / 1_048_576.0
                                        ))
                                        .small()
                                        .weak(),
                                    );
                                });
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .add_enabled(
                                            !running,
                                            egui::Button::new(tr(
                                                language,
                                                "Download ZIP",
                                                "Descargar ZIP",
                                            )),
                                        )
                                        .clicked()
                                    {
                                        let default_name = format!("{}.zip", world.name);
                                        if let Some(dest) = rfd::FileDialog::new()
                                            .set_file_name(&default_name)
                                            .save_file()
                                        {
                                            self.start_admin_action(
                                                ServerAdminAction::DownloadWorld {
                                                    world: world.clone(),
                                                    dest_zip: dest,
                                                },
                                                ui.ctx(),
                                            );
                                        }
                                    }
                                    if ui
                                        .add_enabled(
                                            !running,
                                            egui::Button::new(
                                                RichText::new(tr(language, "Delete", "Eliminar"))
                                                    .color(p.danger),
                                            ),
                                        )
                                        .clicked()
                                    {
                                        self.server_admin.confirm_prompt =
                                            Some(WorldConfirmPrompt {
                                                action: PendingWorldAction::Delete(world.clone()),
                                                backup_first: true,
                                            });
                                    }
                                });
                            });
                            ui.add_space(4.0);
                        }
                    });
            },
        );
    }

    fn queue_world_upload(&mut self, local_path: PathBuf, world_name: String, ctx: &egui::Context) {
        let existing = self
            .server_admin
            .snapshot
            .as_ref()
            .and_then(|s| s.worlds.iter().find(|w| w.name == world_name))
            .cloned();
        if let Some(existing) = existing {
            self.server_admin.confirm_prompt = Some(WorldConfirmPrompt {
                action: PendingWorldAction::OverwriteUpload {
                    local_path,
                    world_name,
                    existing,
                },
                backup_first: true,
            });
        } else {
            self.start_admin_action(
                ServerAdminAction::UploadWorld {
                    local_path,
                    world_name,
                    existing_world: None,
                    backup_dir: None,
                },
                ctx,
            );
        }
    }

    fn ui_admin_lists_card(&mut self, ui: &mut Ui, p: &Palette, running: bool) {
        let language = self.language;
        card(
            ui,
            tr(
                language,
                "Player Access Lists",
                "Listas de Acceso de Jugadores",
            ),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (tab, label) in [
                        (
                            AccessListTab::Admins,
                            tr(language, "Admins (adminlist.txt)", "Admins (adminlist.txt)"),
                        ),
                        (
                            AccessListTab::Banned,
                            tr(
                                language,
                                "Blocklist (bannedlist.txt)",
                                "Bloqueados (bannedlist.txt)",
                            ),
                        ),
                        (
                            AccessListTab::Permitted,
                            tr(
                                language,
                                "Permitted (permittedlist.txt)",
                                "Permitidos (permittedlist.txt)",
                            ),
                        ),
                    ] {
                        if ui
                            .selectable_label(self.server_admin.list_tab == tab, label)
                            .clicked()
                        {
                            self.server_admin.list_tab = tab;
                        }
                    }
                });

                ui.add_space(4.0);
                if self.server_admin.snapshot.is_none() {
                    ui.label(
                        RichText::new(tr(
                            language,
                            "Click 'Refresh from Server' to load adminlist, bannedlist, and permittedlist.",
                            "Haz clic en 'Actualizar desde Servidor' para cargar las listas.",
                        ))
                        .weak(),
                    );
                    return;
                }

                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(
                        &mut self.server_admin.show_raw_lists,
                        tr(language, "Raw text editor", "Editor de texto sin formato"),
                    );
                    if self.server_admin.dirty_lists {
                        badge(
                            ui,
                            tr(language, "Unsaved changes", "Cambios sin guardar"),
                            p.warning,
                        );
                    }
                });

                let list_tab = self.server_admin.list_tab;
                if self.server_admin.show_raw_lists {
                    if let Some(snap) = self.server_admin.snapshot.as_mut() {
                        let text = match list_tab {
                            AccessListTab::Admins => &mut snap.lists.admins,
                            AccessListTab::Banned => &mut snap.lists.banned,
                            AccessListTab::Permitted => &mut snap.lists.permitted,
                        };
                        if ui
                            .add(
                                egui::TextEdit::multiline(text)
                                    .desired_rows(12)
                                    .desired_width(f32::INFINITY)
                                    .font(egui::TextStyle::Monospace),
                            )
                            .changed()
                        {
                            self.server_admin.dirty_lists = true;
                        }
                    }
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.server_admin.new_entry_id)
                                .hint_text(tr(
                                    language,
                                    "SteamID64 or PlayFab ID…",
                                    "SteamID64 o PlayFab ID…",
                                ))
                                .desired_width(190.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.server_admin.new_entry_note)
                                .hint_text(tr(language, "Optional note…", "Nota opcional…"))
                                .desired_width(140.0),
                        );
                        if ui.button(tr(language, "Add", "Agregar")).clicked() {
                            let id = self.server_admin.new_entry_id.clone();
                            let note = self.server_admin.new_entry_note.clone();
                            if let Some(snap) = self.server_admin.snapshot.as_mut() {
                                let target = match list_tab {
                                    AccessListTab::Admins => &mut snap.lists.admins,
                                    AccessListTab::Banned => &mut snap.lists.banned,
                                    AccessListTab::Permitted => &mut snap.lists.permitted,
                                };
                                match AccessLists::add_entry(
                                    target,
                                    &id,
                                    (!note.trim().is_empty()).then_some(note.as_str()),
                                ) {
                                    Ok(updated) => {
                                        *target = updated;
                                        self.server_admin.new_entry_id.clear();
                                        self.server_admin.new_entry_note.clear();
                                        self.server_admin.dirty_lists = true;
                                    }
                                    Err(err) => self.status_message = Some((err, true)),
                                }
                            }
                        }
                    });

                    ui.add_space(4.0);
                    let entries = self
                        .server_admin
                        .snapshot
                        .as_ref()
                        .map(|snap| match list_tab {
                            AccessListTab::Admins => AccessLists::parse_entries(&snap.lists.admins),
                            AccessListTab::Banned => AccessLists::parse_entries(&snap.lists.banned),
                            AccessListTab::Permitted => {
                                AccessLists::parse_entries(&snap.lists.permitted)
                            }
                        })
                        .unwrap_or_default();

                    if entries.is_empty() {
                        ui.label(
                            RichText::new(tr(language, "List is empty.", "La lista está vacía."))
                                .weak(),
                        );
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("admin_list_entries")
                            .min_scrolled_height(180.0)
                            .max_height(320.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (id, note) in entries {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&id).monospace());
                                        if let Some(note) = note {
                                            ui.label(
                                                RichText::new(format!("({})", note)).small().weak(),
                                            );
                                        }
                                        if ui
                                            .small_button(tr(language, "Remove", "Quitar"))
                                            .clicked()
                                        {
                                            if let Some(snap) = self.server_admin.snapshot.as_mut()
                                            {
                                                let target = match list_tab {
                                                    AccessListTab::Admins => &mut snap.lists.admins,
                                                    AccessListTab::Banned => &mut snap.lists.banned,
                                                    AccessListTab::Permitted => {
                                                        &mut snap.lists.permitted
                                                    }
                                                };
                                                *target = AccessLists::remove_entry(target, &id);
                                                self.server_admin.dirty_lists = true;
                                            }
                                        }
                                    });
                                }
                            });
                    }
                }

                ui.add_space(8.0);
                if ui
                    .add_enabled(
                        !running,
                        egui::Button::new(
                            RichText::new(tr(
                                language,
                                "Save Lists to Server",
                                "Guardar Listas en Servidor",
                            ))
                            .color(p.on_accent)
                            .strong(),
                        )
                        .fill(p.accent),
                    )
                    .clicked()
                {
                    if let Some(snap) = &self.server_admin.snapshot {
                        self.start_admin_action(
                            ServerAdminAction::SaveAccessLists(snap.lists.clone()),
                            ui.ctx(),
                        );
                    }
                }
            },
        );
    }

    pub(super) fn world_confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut prompt) = self.server_admin.confirm_prompt.take() else {
            return;
        };
        let language = self.language;
        let p = Palette::new(self.theme, self.effects.active());
        let mut keep_open = true;
        let title = match &prompt.action {
            PendingWorldAction::Delete(_) => tr(
                language,
                "Confirm World Deletion",
                "Confirmar Eliminación de Mundo",
            ),
            PendingWorldAction::OverwriteUpload { .. } => tr(
                language,
                "Confirm World Overwrite",
                "Confirmar Sobrescritura de Mundo",
            ),
        };

        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_max_width(440.0);
                let desc = match &prompt.action {
                    PendingWorldAction::Delete(w) => format!(
                        "{} '{}'",
                        tr(
                            language,
                            "This will permanently delete the remote world",
                            "Esto eliminará permanentemente el mundo remoto"
                        ),
                        w.name
                    ),
                    PendingWorldAction::OverwriteUpload { world_name, .. } => format!(
                        "{} '{}'",
                        tr(
                            language,
                            "A world with this name already exists on the server and will be overwritten:",
                            "Ya existe un mundo con este nombre en el servidor y será sobrescrito:"
                        ),
                        world_name
                    ),
                };
                ui.label(desc);
                ui.add_space(6.0);
                ui.checkbox(
                    &mut prompt.backup_first,
                    tr(
                        language,
                        "Create a local ZIP backup before continuing (recommended)",
                        "Crear una copia de seguridad ZIP local antes de continuar (recomendado)",
                    ),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if primary(ui, tr(language, "Confirm", "Confirmar")).clicked() {
                        let backup_dir = prompt
                            .backup_first
                            .then(|| sync::expand_tilde(&self.sync.config.backup_dir));
                        let action = match prompt.action.clone() {
                            PendingWorldAction::Delete(world) => {
                                ServerAdminAction::DeleteWorld { world, backup_dir }
                            }
                            PendingWorldAction::OverwriteUpload {
                                local_path,
                                world_name,
                                existing,
                            } => ServerAdminAction::UploadWorld {
                                local_path,
                                world_name,
                                existing_world: Some(existing),
                                backup_dir,
                            },
                        };
                        keep_open = false;
                        self.start_admin_action(action, ctx);
                    }
                    if ui
                        .button(RichText::new(tr(language, "Cancel", "Cancelar")).color(p.muted))
                        .clicked()
                    {
                        keep_open = false;
                    }
                });
            });

        if keep_open {
            self.server_admin.confirm_prompt = Some(prompt);
        }
    }
}
