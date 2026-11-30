use super::ui::tr;
use super::*;
use crate::server_backup::BackupSelection;
use components::{card, path};

impl ModpackApp {
    pub(super) fn ui_server_backup(&mut self, ui: &mut Ui) {
        let language = self.language;
        let p = Palette::for_ui(ui);
        let running = self.any_server_op_running();

        card(
            ui,
            tr(
                language,
                "Backup Destination & Server",
                "Destino de Copias y Servidor",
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
                    egui::ComboBox::from_id_salt("backup_server_select")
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
                        RichText::new(tr(language, "Backup folder:", "Carpeta de copias:"))
                            .small()
                            .strong(),
                    );
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.sync.config.backup_dir)
                                .desired_width(340.0),
                        )
                        .changed()
                    {
                        self.server_backup
                            .refresh_local_backups(&self.sync.config.backup_dir);
                    }
                    if ui.button(tr(language, "Browse…", "Examinar…")).clicked() {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            self.sync.config.backup_dir = dir.display().to_string();
                            self.server_backup
                                .refresh_local_backups(&self.sync.config.backup_dir);
                            let _ = self.sync.persist();
                        }
                    }
                    if ui
                        .button(tr(
                            language,
                            "Open Backups Folder",
                            "Abrir Carpeta de Copias",
                        ))
                        .clicked()
                    {
                        self.open_backup_dir(ui.ctx());
                    }
                });
            },
        );

        if ui.available_width() >= components::SYNC_BREAKPOINT {
            ui.columns(2, |columns| {
                self.ui_backup_scope_card(&mut columns[0], &p, running);
                self.ui_backup_history_card(&mut columns[1], &p);
            });
        } else {
            self.ui_backup_scope_card(ui, &p, running);
            self.ui_backup_history_card(ui, &p);
        }
    }

    fn ui_backup_scope_card(&mut self, ui: &mut Ui, p: &Palette, running: bool) {
        let language = self.language;
        card(
            ui,
            tr(language, "Backup Scope", "Alcance de la Copia"),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(tr(language, "Preset: Everything", "Preajuste: Todo"))
                        .clicked()
                    {
                        self.server_backup.selection = BackupSelection {
                            backup_everything: true,
                            exclude_game_binaries: true,
                            ..Default::default()
                        };
                    }
                    if ui
                        .button(tr(
                            language,
                            "Preset: Worlds + PUP_FPS State",
                            "Preajuste: Mundos + Estado PUP_FPS",
                        ))
                        .clicked()
                    {
                        self.server_backup.selection = BackupSelection {
                            backup_everything: false,
                            worlds: true,
                            access_lists: true,
                            mods_plugins: false,
                            mods_config: false,
                            mods_cache: true,
                            bepinex_core: false,
                            ..Default::default()
                        };
                    }
                    if ui
                        .button(tr(
                            language,
                            "Preset: Mods & Configs",
                            "Preajuste: Mods y Configs",
                        ))
                        .clicked()
                    {
                        self.server_backup.selection = BackupSelection {
                            backup_everything: false,
                            worlds: false,
                            access_lists: false,
                            mods_plugins: true,
                            mods_config: true,
                            mods_cache: false,
                            bepinex_core: false,
                            ..Default::default()
                        };
                    }
                });

                ui.add_space(6.0);
                let sel = &mut self.server_backup.selection;
                ui.checkbox(
                    &mut sel.backup_everything,
                    RichText::new(tr(
                        language,
                        "Backup Everything (full server root)",
                        "Respaldar Todo (raíz completa del servidor)",
                    ))
                    .strong(),
                );
                if sel.backup_everything {
                    ui.indent("full_backup_opts", |ui| {
                        ui.checkbox(
                            &mut sel.exclude_game_binaries,
                            tr(
                                language,
                                "Exclude reinstallable Steam & game binaries (Steam, steamcmd, UnityPlayer.so, etc.)",
                                "Excluir binarios reinstalables de Steam y del juego (Steam, steamcmd, UnityPlayer.so, etc.)",
                            ),
                        );
                    });
                } else {
                    ui.checkbox(
                        &mut sel.worlds,
                        tr(
                            language,
                            "Worlds & Saves (worlds_local)",
                            "Mundos y Guardados (worlds_local)",
                        ),
                    );
                    if sel.worlds {
                        ui.indent("world_backup_opts", |ui| {
                            ui.checkbox(
                                &mut sel.include_world_auto_backups,
                                tr(
                                    language,
                                    "Include Valheim *_backup_* folders",
                                    "Incluir carpetas *_backup_* de Valheim",
                                ),
                            );
                        });
                    }
                    ui.checkbox(
                        &mut sel.access_lists,
                        tr(
                            language,
                            "Access Lists & Prefs (adminlist, bannedlist, permittedlist, prefs)",
                            "Listas de Acceso y Prefs (adminlist, bannedlist, permittedlist, prefs)",
                        ),
                    );
                    ui.checkbox(
                        &mut sel.mods_plugins,
                        tr(
                            language,
                            "Mods Plugins (/BepInEx/plugins)",
                            "Plugins de Mods (/BepInEx/plugins)",
                        ),
                    );
                    ui.checkbox(
                        &mut sel.mods_config,
                        tr(
                            language,
                            "Mods Configs (/BepInEx/config excluding caches)",
                            "Configuraciones de Mods (/BepInEx/config sin cachés)",
                        ),
                    );
                    ui.checkbox(
                        &mut sel.mods_cache,
                        tr(
                            language,
                            "Mods Cache & Runtime State (includes PUPSafeGraustenCombiner baked world data)",
                            "Caché y Estado de Mods (incluye datos de mundos de PUPSafeGraustenCombiner)",
                        ),
                    );
                    ui.checkbox(
                        &mut sel.bepinex_core,
                        tr(
                            language,
                            "BepInEx Core & Launcher (/BepInEx/core, /doorstop_libs, wrapper)",
                            "Núcleo BepInEx e Iniciador (/BepInEx/core, /doorstop_libs, wrapper)",
                        ),
                    );
                }

                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            !running,
                            egui::Button::new(
                                RichText::new(tr(language, "Create Backup ZIP", "Crear Copia ZIP"))
                                    .color(p.on_accent)
                                    .strong(),
                            )
                            .fill(p.accent),
                        )
                        .clicked()
                    {
                        self.start_backup(ui.ctx());
                    }
                    if self.server_backup.running {
                        ui.spinner();
                        if ui.button(tr(language, "Cancel", "Cancelar")).clicked() {
                            if let Some(cancel) = &self.server_backup.cancel {
                                cancel.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                });

                if let Some(progress) = &self.server_backup.progress {
                    ui.add(
                        egui::ProgressBar::new(
                            progress.current as f32 / progress.total.max(1) as f32,
                        )
                        .text(&progress.label),
                    );
                }

                if let Some(summary) = &self.server_backup.last_summary {
                    ui.add_space(6.0);
                    ui.colored_label(
                        p.success,
                        format!(
                            "{}: {} files · {:.2} MB ({:.1} s)",
                            tr(language, "Last backup", "Última copia"),
                            summary.file_count,
                            summary.total_bytes as f64 / 1_048_576.0,
                            summary.elapsed_secs
                        ),
                    );
                    path(
                        ui,
                        tr(language, "Archive", "Archivo"),
                        &summary.archive_path.display().to_string(),
                    );
                }
            },
        );
    }

    fn ui_backup_history_card(&mut self, ui: &mut Ui, p: &Palette) {
        let language = self.language;
        card(
            ui,
            tr(
                language,
                "Activity Log & Local Backups",
                "Registro y Copias Locales",
            ),
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("backup_log_scroll")
                    .min_scrolled_height(140.0)
                    .max_height(240.0)
                    .auto_shrink([false, true])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for entry in &self.server_backup.logs {
                            let color = match entry.level {
                                LogLevel::Info => p.info,
                                LogLevel::Success => p.success,
                                LogLevel::Warning => p.warning,
                                LogLevel::Error => p.danger,
                            };
                            ui.colored_label(color, &entry.message);
                        }
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr(language, "Saved ZIP Backups", "Copias ZIP Guardadas"))
                            .small()
                            .strong(),
                    );
                    if ui
                        .small_button(tr(language, "Refresh", "Actualizar"))
                        .clicked()
                    {
                        self.server_backup
                            .refresh_local_backups(&self.sync.config.backup_dir);
                    }
                });

                if self.server_backup.local_backups.is_empty() {
                    ui.label(
                        RichText::new(tr(
                            language,
                            "No backup ZIPs found in the backup folder yet.",
                            "Aún no hay copias ZIP en la carpeta de copias.",
                        ))
                        .weak(),
                    );
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt("local_backups_scroll")
                        .min_scrolled_height(140.0)
                        .max_height(240.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for item in &self.server_backup.local_backups {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(&item.name).monospace());
                                    ui.label(
                                        RichText::new(format!(
                                            "{:.2} MB",
                                            item.size_bytes as f64 / 1_048_576.0
                                        ))
                                        .small()
                                        .weak(),
                                    );
                                });
                            }
                        });
                }
            },
        );
    }
}
