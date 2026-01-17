use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use walkdir::WalkDir;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([800.0, 600.0])
            .with_min_inner_size([600.0, 400.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Duplicate Finder",
        options,
        Box::new(|_cc| Ok(Box::new(DupFinderApp::default()))),
    )
}

#[derive(Default)]
struct DupFinderApp {
    selected_path: Option<PathBuf>,
    min_size: String,
    scan_state: ScanState,
    duplicates: Vec<DuplicateGroup>,
    selected_for_deletion: HashSet<PathBuf>,
    status_message: String,
    receiver: Option<Receiver<ScanMessage>>,
}

#[derive(Default, Clone)]
enum ScanState {
    #[default]
    Idle,
    Scanning {
        phase: String,
        progress: f32,
    },
    Complete,
}

#[derive(Clone)]
struct DuplicateGroup {
    files: Vec<PathBuf>,
    file_size: u64,
}

enum ScanMessage {
    Progress { phase: String, progress: f32 },
    Complete { duplicates: Vec<DuplicateGroup> },
}

fn parse_size(size_str: &str) -> u64 {
    let size_str = size_str.trim().to_uppercase();
    if let Some(num) = size_str.strip_suffix("GB") {
        num.trim().parse::<u64>().unwrap_or(0) * 1024 * 1024 * 1024
    } else if let Some(num) = size_str.strip_suffix("MB") {
        num.trim().parse::<u64>().unwrap_or(0) * 1024 * 1024
    } else if let Some(num) = size_str.strip_suffix("KB") {
        num.trim().parse::<u64>().unwrap_or(0) * 1024
    } else {
        size_str.parse::<u64>().unwrap_or(0)
    }
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{} bytes", bytes)
    }
}

fn calculate_hash(path: &PathBuf) -> std::io::Result<String> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut hasher = blake3::Hasher::new();

    let mut buffer = [0u8; 65536];
    loop {
        let bytes_read = std::io::Read::read(&mut reader, &mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }

    Ok(hasher.finalize().to_hex().to_string())
}

fn scan_directory(path: PathBuf, min_size: u64, sender: Sender<ScanMessage>) {
    // Phase 1: Collect files and group by size
    sender
        .send(ScanMessage::Progress {
            phase: "Scanning files...".to_string(),
            progress: 0.0,
        })
        .ok();

    let mut size_map: HashMap<u64, Vec<PathBuf>> = HashMap::new();

    for entry in WalkDir::new(&path)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let entry_path = entry.path();
        if entry_path.is_file() {
            if let Ok(metadata) = fs::metadata(entry_path) {
                let size = metadata.len();
                if size >= min_size {
                    size_map
                        .entry(size)
                        .or_default()
                        .push(entry_path.to_path_buf());
                }
            }
        }
    }

    // Filter to only sizes with multiple files
    let candidates: Vec<_> = size_map
        .into_iter()
        .filter(|(_, files)| files.len() > 1)
        .collect();

    if candidates.is_empty() {
        sender
            .send(ScanMessage::Complete { duplicates: vec![] })
            .ok();
        return;
    }

    let total_candidates: usize = candidates.iter().map(|(_, f)| f.len()).sum();
    let mut processed = 0;

    // Phase 2: Calculate hashes for candidates
    let mut hash_map: HashMap<String, Vec<PathBuf>> = HashMap::new();

    for (_, files) in candidates {
        for file_path in files {
            if let Ok(hash) = calculate_hash(&file_path) {
                hash_map.entry(hash).or_default().push(file_path);
            }
            processed += 1;
            let progress = processed as f32 / total_candidates as f32;
            sender
                .send(ScanMessage::Progress {
                    phase: format!("Hashing files... ({}/{})", processed, total_candidates),
                    progress,
                })
                .ok();
        }
    }

    // Filter to actual duplicates
    let duplicates: Vec<DuplicateGroup> = hash_map
        .into_iter()
        .filter(|(_, files)| files.len() > 1)
        .map(|(_, files)| {
            let file_size = fs::metadata(&files[0]).map(|m| m.len()).unwrap_or(0);
            DuplicateGroup { files, file_size }
        })
        .collect();

    sender.send(ScanMessage::Complete { duplicates }).ok();
}

impl eframe::App for DupFinderApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Process messages from background thread
        let mut clear_receiver = false;
        if let Some(ref receiver) = self.receiver {
            while let Ok(msg) = receiver.try_recv() {
                match msg {
                    ScanMessage::Progress { phase, progress } => {
                        self.scan_state = ScanState::Scanning { phase, progress };
                        ctx.request_repaint();
                    }
                    ScanMessage::Complete { duplicates } => {
                        let count = duplicates.len();
                        self.duplicates = duplicates;
                        self.scan_state = ScanState::Complete;
                        self.status_message = if count > 0 {
                            format!("Found {} duplicate groups", count)
                        } else {
                            "No duplicates found".to_string()
                        };
                        clear_receiver = true;
                    }
                }
            }
        }
        if clear_receiver {
            self.receiver = None;
        }

        // Top panel - controls
        egui::TopBottomPanel::top("top_panel").show(ctx, |ui| {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Select Folder...").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                        self.selected_path = Some(path);
                    }
                }

                if let Some(ref path) = self.selected_path {
                    ui.label(path.display().to_string());
                } else {
                    ui.label("No folder selected");
                }
            });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Min size:");
                ui.add(egui::TextEdit::singleline(&mut self.min_size).desired_width(80.0));
                ui.label("(e.g., 1KB, 1MB)");

                ui.add_space(20.0);

                let can_scan = self.selected_path.is_some() && matches!(self.scan_state, ScanState::Idle | ScanState::Complete);
                if ui.add_enabled(can_scan, egui::Button::new("Scan")).clicked() {
                    self.start_scan();
                }
            });
            ui.add_space(8.0);
        });

        // Bottom panel - status and actions
        egui::TopBottomPanel::bottom("bottom_panel").show(ctx, |ui| {
            ui.add_space(4.0);

            match &self.scan_state {
                ScanState::Scanning { phase, progress } => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(phase);
                    });
                    ui.add(egui::ProgressBar::new(*progress).show_percentage());
                    ctx.request_repaint();
                }
                _ => {
                    ui.horizontal(|ui| {
                        ui.label(&self.status_message);

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !self.selected_for_deletion.is_empty() {
                                let count = self.selected_for_deletion.len();
                                if ui.button(format!("Delete {} selected", count)).clicked() {
                                    self.delete_selected();
                                }
                            }
                        });
                    });
                }
            }

            ui.add_space(4.0);
        });

        // Central panel - results
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.duplicates.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label("Select a folder and click Scan to find duplicates");
                });
            } else {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let mut total_recoverable: u64 = 0;

                    for (group_idx, group) in self.duplicates.iter().enumerate() {
                        let recoverable = group.file_size * (group.files.len() as u64 - 1);
                        total_recoverable += recoverable;

                        ui.group(|ui| {
                            ui.horizontal(|ui| {
                                ui.strong(format!("Group {}", group_idx + 1));
                                ui.label(format!(
                                    "({} files, {} each, {} recoverable)",
                                    group.files.len(),
                                    format_size(group.file_size),
                                    format_size(recoverable)
                                ));
                            });

                            for (file_idx, file_path) in group.files.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    let mut is_selected =
                                        self.selected_for_deletion.contains(file_path);
                                    if ui.checkbox(&mut is_selected, "").changed() {
                                        if is_selected {
                                            self.selected_for_deletion.insert(file_path.clone());
                                        } else {
                                            self.selected_for_deletion.remove(file_path);
                                        }
                                    }

                                    if file_idx == 0 {
                                        ui.colored_label(egui::Color32::GREEN, "[original]");
                                    } else {
                                        ui.colored_label(egui::Color32::LIGHT_RED, "[duplicate]");
                                    }

                                    ui.label(file_path.display().to_string());
                                });
                            }
                        });
                        ui.add_space(4.0);
                    }

                    ui.separator();
                    ui.label(format!(
                        "Total: {} duplicate groups, {} potentially recoverable",
                        self.duplicates.len(),
                        format_size(total_recoverable)
                    ));
                });
            }
        });
    }
}

impl DupFinderApp {
    fn start_scan(&mut self) {
        if let Some(ref path) = self.selected_path {
            let (sender, receiver) = channel();
            self.receiver = Some(receiver);
            self.duplicates.clear();
            self.selected_for_deletion.clear();
            self.scan_state = ScanState::Scanning {
                phase: "Starting...".to_string(),
                progress: 0.0,
            };

            let path = path.clone();
            let min_size = if self.min_size.is_empty() {
                1
            } else {
                parse_size(&self.min_size)
            };

            thread::spawn(move || {
                scan_directory(path, min_size, sender);
            });
        }
    }

    fn delete_selected(&mut self) {
        let mut deleted_count = 0;
        let mut error_count = 0;

        for path in self.selected_for_deletion.drain() {
            match fs::remove_file(&path) {
                Ok(_) => {
                    deleted_count += 1;
                    // Remove from duplicates list
                    for group in &mut self.duplicates {
                        group.files.retain(|f| f != &path);
                    }
                }
                Err(_) => error_count += 1,
            }
        }

        // Remove empty groups
        self.duplicates.retain(|g| g.files.len() > 1);

        self.status_message = if error_count > 0 {
            format!(
                "Deleted {} files ({} errors)",
                deleted_count, error_count
            )
        } else {
            format!("Deleted {} files", deleted_count)
        };
    }
}
