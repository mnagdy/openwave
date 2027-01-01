#[path = "gui_design.rs"]
mod design;
#[cfg(test)]
#[path = "gui_tests.rs"]
mod tests;
use anyhow::{Context, Result};
use design::Symbol;
use eframe::egui::{self, Color32, RichText};
use egui_plot::{Line, Plot, PlotPoints, Points};
use open_room::{
    audio,
    device::{self, Device},
    dsp::{self, Point},
    listening::{CurvePreset, Placement},
    measurement::{self, PairCapture, PositionState},
    nad_filters::{self, FilterRow, PlayerFilters},
    nad_stimulus, nad_transfer, nad_upload, nad_v2, native_dsp, resample,
    session::{Measurement, Session},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::mpsc::{self, Receiver},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

pub fn run(address: Option<String>, demo: bool) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!(
                "../assets/OpenWave.png"
            ))?)
            .with_fullsize_content_view(true)
            .with_title_shown(false)
            .with_titlebar_shown(false)
            .with_inner_size([1150., 805.])
            .with_min_inner_size([980., 720.]),
        ..Default::default()
    };
    eframe::run_native(
        "OpenWave",
        options,
        Box::new(move |cc| {
            design::configure(&cc.egui_ctx);
            Ok(Box::new(App::new(address, demo)))
        }),
    )
    .map_err(|e| anyhow::anyhow!(e.to_string()))
}

enum Done {
    Devices(Vec<Device>, Vec<String>),
    Native(Box<PlayerState>),
    Audio(
        Vec<audio::AudioInput>,
        Vec<audio::AudioInput>,
        Option<String>,
        Option<String>,
    ),
    Session(Session),
    Measurement(Measurement),
    Measurements(PairCapture),
    Progress(String),
    Filters(BTreeMap<usize, Vec<f32>>, Vec<String>),
    Message(String),
    Package(nad_transfer::TransferPackage),
    Upload(nad_upload::UploadReceipt),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureRoute {
    Mac,
    Network,
    Wav,
}

struct PlayerState {
    address: String,
    port: u16,
    native: Option<nad_v2::NativeDevice>,
    filters: Option<PlayerFilters>,
    message: String,
    warning: Option<String>,
}

impl PlayerState {
    fn load(address: String, port: u16) -> Result<Done> {
        let native = nad_v2::inspect(&address, port)?;
        let message = format!(
            "Native service verified · {} {} · {} speakers",
            native.manufacturer, native.model, native.speakers
        );
        let (filters, warning) = if native.manufacturer == "NAD" && native.model == "M10" {
            match PlayerFilters::read(&address, port) {
                Ok(list) => (Some(list), None),
                Err(e) => (None, Some(format!("Filter removal unavailable. {e:#}"))),
            }
        } else {
            (None, None)
        };
        Ok(Done::Native(Box::new(Self {
            address,
            port,
            native: Some(native),
            filters,
            message,
            warning,
        })))
    }

    fn remove(list: PlayerFilters, address: String, index: u32, name: String) -> Result<Done> {
        let port = list.endpoint().port();
        let filters = list.remove(index)?;
        // A later failure to refresh upload capabilities must never be reported
        // as a failed deletion, which might prompt a second attempt.
        let (native, warning) = match nad_v2::inspect(&address, port) {
            Ok(d) => (Some(d), None),
            Err(_) => (
                None,
                Some("Filter removed. Refresh amplifier capabilities before exporting.".into()),
            ),
        };
        Ok(Done::Native(Box::new(Self {
            address,
            port,
            native,
            filters: Some(filters),
            message: format!("Removed “{name}” from the player and verified the empty slot."),
            warning,
        })))
    }
}

fn filter_list(
    ui: &mut egui::Ui,
    player: &str,
    address: &str,
    rows: &[FilterRow<'_>],
    pending: &mut Option<u32>,
) -> Option<u32> {
    ui.separator();
    ui.horizontal(|ui| {
        ui.strong("Dirac filters");
        design::caption(ui, format!("{player} · {} saved", rows.len()));
    });
    let mut confirmed = None;
    if let Some(row) = rows
        .iter()
        .find(|row| Some(row.index) == *pending && row.removable)
    {
        ui.label(format!("Remove “{}” from {player}?", row.name));
        design::caption(
            ui,
            format!("NAD M10 · {address} · Filter index {}", row.index),
        );
        ui.label("This permanently removes the filter from the player. Your saved projects stay on this Mac.");
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                *pending = None;
            } else if ui
                .button(egui::RichText::new("Remove filter").color(ui.visuals().error_fg_color))
                .clicked()
            {
                confirmed = Some(row.index);
                *pending = None;
            }
        });
    } else {
        *pending = None;
        if rows.is_empty() {
            ui.label("No saved Dirac filters.");
        }
        for row in rows {
            ui.push_id(row.index, |ui| {
                ui.horizontal_wrapped(|ui| {
                    design::caption(ui, format!("Index {}", row.index));
                    ui.label(row.name);
                    if row.active {
                        ui.colored_label(ui.visuals().hyperlink_color, "Active");
                    } else if row.removable {
                        if ui.button("Remove…").clicked() {
                            *pending = Some(row.index);
                        }
                    } else {
                        design::caption(ui, "Protected · identity or format unavailable");
                    }
                })
            });
        }
        if rows.iter().any(|row| row.active) {
            ui.small("To remove the active filter, switch to another filter or turn Dirac off in BluOS, then refresh amplifier capabilities.");
        }
    }
    confirmed
}

struct App {
    route: CaptureRoute,
    session: Session,
    tab: usize,
    address: String,
    devices: Vec<Device>,
    native: Option<nad_v2::NativeDevice>,
    native_endpoint: Option<(String, u16)>,
    native_package: Option<nad_transfer::TransferPackage>,
    native_slot: u32,
    saved_filters: Option<PlayerFilters>,
    pending_removal: Option<u32>,
    transfer_ack: bool,
    inputs: Vec<audio::AudioInput>,
    outputs: Vec<audio::AudioInput>,
    input: String,
    output: String,
    input_channel: usize,
    output_channels: [usize; 2],
    wav_channel: usize,
    seconds: f64,
    status: String,
    error: Option<String>,
    job: Option<Receiver<std::result::Result<Done, String>>>,
    measuring_pair: bool,
    filters: BTreeMap<usize, Vec<f32>>,
    plot_edit: bool,
    play_ack: bool,
    network_ack: bool,
    cancel: Arc<AtomicBool>,
    averages: BTreeMap<usize, Vec<Point>>,
    placement: Placement,
    high_plane: bool,
    preset_preview: Option<CurvePreset>,
    previous_target: Option<Vec<Point>>,
    show_help: bool,
    jump_to_responses: bool,
    logo: Option<egui::TextureHandle>,
}
impl App {
    fn new(address: Option<String>, demo: bool) -> Self {
        let mut a = Self::offline(address.clone(), demo);
        if let Some(ip) = address {
            a.start("Reading player identity…", move || {
                Ok(Done::Devices(vec![device::probe(&ip)?], vec![]))
            })
        } else {
            a.refresh_audio()
        };
        a
    }
    fn offline(address: Option<String>, demo: bool) -> Self {
        Self {
            session: if demo {
                Session::demo()
            } else {
                Session::default()
            },
            route: CaptureRoute::Mac,
            tab: if demo { 2 } else { 0 },
            address: address.clone().unwrap_or_default(),
            devices: vec![],
            native: None,
            native_endpoint: None,
            native_package: None,
            native_slot: 1,
            saved_filters: None,
            pending_removal: None,
            transfer_ack: false,
            inputs: vec![],
            outputs: vec![],
            input: String::new(),
            output: String::new(),
            input_channel: 0,
            output_channels: [0, 1],
            wav_channel: 0,
            seconds: 8.,
            status: "Ready. Choose your player and microphone.".into(),
            error: None,
            job: None,
            measuring_pair: false,
            filters: BTreeMap::new(),
            plot_edit: false,
            play_ack: false,
            network_ack: false,
            cancel: Arc::new(AtomicBool::new(false)),
            averages: BTreeMap::new(),
            placement: Placement::Main,
            high_plane: true,
            preset_preview: None,
            previous_target: None,
            show_help: false,
            jump_to_responses: false,
            logo: None,
        }
    }
    fn start<F>(&mut self, label: &str, f: F)
    where
        F: FnOnce() -> Result<Done> + Send + 'static,
    {
        self.start_with_progress(label, move |_| f());
    }
    fn start_with_progress<F>(&mut self, label: &str, f: F)
    where
        F: FnOnce(mpsc::Sender<std::result::Result<Done, String>>) -> Result<Done> + Send + 'static,
    {
        if self.job.is_some() {
            return;
        }
        self.error = None;
        self.cancel.store(false, Ordering::Relaxed);
        self.status = label.into();
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        std::thread::spawn(move || {
            let result = f(tx.clone()).map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
        });
    }
    fn clear_player(&mut self) {
        self.saved_filters = None;
        self.pending_removal = None;
        self.native = None;
        self.native_endpoint = None;
        self.native_package = None;
        self.transfer_ack = false;
        self.network_ack = false;
    }

    fn reset_playback(&mut self) {
        self.play_ack = false;
        self.network_ack = false;
    }

    fn refresh_audio(&mut self) {
        self.start("Finding microphones and audio outputs…", || {
            let devices = audio::device_snapshot()?;
            Ok(Done::Audio(
                devices.inputs,
                devices.outputs,
                devices.default_input,
                devices.default_output,
            ))
        })
    }
    fn poll(&mut self) {
        let res = match &self.job {
            Some(rx) => match rx.try_recv() {
                Ok(x) => Some(x),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Background operation ended unexpectedly".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            },
            None => None,
        };
        if let Some(r) = res {
            if let Ok(Done::Progress(status)) = &r {
                if !self.cancel.load(Ordering::Relaxed) {
                    self.status = status.clone();
                }
                return;
            }
            self.job = None;
            self.measuring_pair = false;
            match r {
                Ok(Done::Progress(_)) => unreachable!(),
                Ok(Done::Measurements(pair)) => self.accept_pair(pair),
                Err(e) => {
                    self.status = "Operation could not complete.".into();
                    self.error = Some(e)
                }
                Ok(Done::Devices(ds, warnings)) => {
                    self.clear_player();
                    self.status = if ds.is_empty() {
                        "No players found. Check the same network and OpenWave’s Local Network access in System Settings, or enter the player IP and Connect.".into()
                    } else {
                        format!(
                            "Found {} {}.",
                            ds.len(),
                            if ds.len() == 1 { "player" } else { "players" }
                        )
                    };
                    if ds.is_empty() && !warnings.is_empty() {
                        self.error = Some(warnings.join("\n"));
                    }
                    if let [player] = ds.as_slice() {
                        self.address = player.address.clone();
                    }
                    self.devices = ds;
                }
                Ok(Done::Native(state)) => {
                    self.clear_player();
                    let PlayerState {
                        address,
                        port,
                        native,
                        filters,
                        message,
                        warning,
                    } = *state;
                    self.address = address.clone();
                    if let Some(player) = self.devices.iter_mut().find(|d| d.address == address) {
                        if let Some(list) = &filters {
                            player.dirac_active = Some(list.filtering_enabled());
                        }
                    }
                    self.native_endpoint = native.as_ref().map(|_| (address, port));
                    self.native = native;
                    self.saved_filters = filters;
                    self.status = message;
                    self.error = warning;
                }
                Ok(Done::Audio(i, o, preferred_input, preferred_output)) => {
                    self.reset_playback();
                    if !i.iter().any(|d| d.name == self.input) {
                        self.input_channel = 0;
                        self.input = preferred_input
                            .filter(|n| i.iter().any(|d| d.name == *n))
                            .or_else(|| i.first().map(|d| d.name.clone()))
                            .unwrap_or_default();
                    }
                    if !o.iter().any(|d| d.name == self.output) {
                        self.output_channels = [0, 1];
                        self.output = preferred_output
                            .filter(|n| o.iter().any(|d| d.name == *n))
                            .or_else(|| o.first().map(|d| d.name.clone()))
                            .unwrap_or_default();
                    }
                    self.inputs = i;
                    self.outputs = o;
                    self.status = if self.input.is_empty() {
                        "No microphones found. Connect a microphone and refresh devices.".into()
                    } else {
                        "Ready".into()
                    }
                }
                Ok(Done::Session(s)) => {
                    self.session = s;
                    self.jump_to_responses = false;
                    self.wav_channel = 0;
                    self.high_plane = true;
                    self.reset_playback();
                    self.plot_edit = false;
                    self.placement = Placement::Main;
                    self.preset_preview = None;
                    self.previous_target = None;
                    self.invalidate();
                    self.select_next_placement();
                    self.tab = if self.session.measurements.is_empty() {
                        0
                    } else {
                        2
                    };
                    self.status = format!("Loaded {} responses.", self.session.measurements.len())
                }
                Ok(Done::Measurement(m)) => {
                    let name = speaker_name(m.channel);
                    let placement = m.placement;
                    self.session.measurements.push(m);
                    self.invalidate();
                    self.status = format!("{name} response added.");
                    if let Some(point) = placement {
                        let state = measurement::position_state(&self.session.measurements, point);
                        if state.complete() {
                            self.wav_channel = 0;
                            self.select_next_placement();
                        } else if matches!(
                            state,
                            PositionState::LeftOnly | PositionState::RightOnly
                        ) {
                            self.wav_channel = usize::from(state == PositionState::LeftOnly);
                            self.status = format!(
                                "{name} added. Choose the other recording for point {}.",
                                point.number()
                            );
                        }
                    }
                }
                Ok(Done::Filters(filters, errors)) => {
                    self.status = match filters.len() {
                        0 => "No filters calculated.".into(),
                        1 => format!(
                            "{} filter ready to save.",
                            speaker_name(*filters.keys().next().unwrap())
                        ),
                        count => format!("{count} filters ready to save."),
                    };
                    if !errors.is_empty() {
                        self.error = Some(errors.join("\n"));
                    }
                    self.filters.extend(filters);
                }
                Ok(Done::Message(s)) => self.status = s,
                Ok(Done::Package(p)) => {
                    self.status = "Amplifier filter package prepared. Hardware validation is pending; nothing was transferred.".into();
                    self.native_package = Some(p);
                }
                Ok(Done::Upload(receipt)) => {
                    self.status = format!("Transfer acknowledged for {} and slot identity checked. Applied sound is unverified. Read amplifier capabilities again to refresh slots.", receipt.name);
                    self.clear_player();
                }
            }
        }
    }
    fn accept_pair(&mut self, pair: PairCapture) {
        let placement = pair.measurements.first().and_then(|m| m.placement);
        let count = pair.measurements.len();
        let needs_review = pair.measurements.iter().any(|m| !m.included);
        self.session.measurements.extend(pair.measurements);
        self.invalidate();
        if let Some(failure) = pair.failure {
            self.status = format!(
                "Position incomplete · {count} of 2 responses recorded. Keep the microphone here."
            );
            self.error = Some(failure);
        } else if count == 2 {
            if placement == Some(self.placement) {
                self.select_next_placement();
            }
            let all_complete = Placement::ALL
                .iter()
                .all(|p| measurement::position_complete(&self.session.measurements, *p));
            self.status = if all_complete && needs_review {
                "All 13 positions recorded for both speakers. Review the responses before including them in averaging.".into()
            } else if all_complete {
                "All 13 positions measured for both speakers. Continue to Shape sound.".into()
            } else if needs_review {
                "Both speakers recorded. Review the takes below before including them.".into()
            } else {
                format!(
                    "Both speakers measured. Move the microphone to point {}.",
                    self.placement.number()
                )
            };
        }
    }
    fn invalidate(&mut self) {
        self.filters.clear();
        self.averages.clear();
        self.native_package = None;
        self.transfer_ack = false;
    }
    fn import_project(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Dirac Live project", &["liveproject"])
            .pick_file()
        {
            self.start("Reading saved measured responses…", move || {
                Ok(Done::Session(Session::from_dirac(&path)?))
            });
        }
    }
    fn open_session(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("OpenWave session", &["json"])
            .pick_file()
        {
            self.start("Opening session…", move || {
                Ok(Done::Session(Session::load(&path)?))
            });
        }
    }
    fn save_session(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_file_name("room.openroom.json")
            .save_file()
        {
            let s = self.session.clone();
            self.start("Saving session…", move || {
                s.save(&path)?;
                Ok(Done::Message(format!("Saved {}", path.display())))
            });
        }
    }
    fn read_player(&mut self, address: String, port: u16) {
        self.clear_player();
        self.address = address.clone();
        self.start(
            "Reading amplifier capabilities and saved filters…",
            move || PlayerState::load(address, port),
        );
    }
    fn draw_saved_filters(&mut self, ui: &mut egui::Ui) {
        let Some(list) = &self.saved_filters else {
            return;
        };
        let rows: Vec<_> = list.rows().collect();
        let Some(index) = filter_list(
            ui,
            list.player(),
            &list.endpoint().to_string(),
            &rows,
            &mut self.pending_removal,
        ) else {
            return;
        };
        let Some(row) = rows.iter().find(|row| row.index == index && row.removable) else {
            return;
        };
        let name = row.name.to_owned();
        let address = self.address.clone();
        let Some(list) = self.saved_filters.take() else {
            return;
        };
        self.clear_player();
        self.start(
            "Checking the selected filter and removing it…",
            move || PlayerState::remove(list, address, index, name),
        );
    }
    fn draw_devices(&mut self, ui: &mut egui::Ui) {
        design::intro(
            ui,
            "Audio setup",
            "Choose your audio devices or import a project. Player discovery is optional for Mac output.",
        );
        design::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                design::section(ui,Symbol::Player,"Amplifier","Keep your Mac and player on the same network.");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui|{
                    if design::primary(ui,"Find players",true).clicked(){
                        self.clear_player();
                        self.start("Searching for players with Bonjour and UPnP…", || {
                            let report = device::discover_report()?;
                            Ok(Done::Devices(report.devices, report.warnings))
                        });
                    }
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                field_label(ui,"Player address");
                let width=(ui.available_width()-105.).min(350.);
                if ui.add(egui::TextEdit::singleline(&mut self.address).hint_text("IP address or IP:port").margin(egui::Margin::symmetric(9.,6.)).desired_width(width)).changed(){self.clear_player();self.status="Enter the player address and choose Connect.".into();}
                if ui.add_enabled(!self.address.trim().is_empty(),egui::Button::new("Connect")).clicked() {
                    self.clear_player();
                    let ip=self.address.trim().to_owned();
                    self.start("Reading player identity…", move || Ok(Done::Devices(vec![device::probe(&ip)?],vec![])));
                }
            });
        for d in self.devices.clone() {
            design::card(ui).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("●").color(Color32::from_rgb(89, 211, 174)));
                    ui.heading(&d.name);
                    ui.label(format!("NAD {} · BluOS {}", d.model, d.firmware));
                });
                design::caption(ui,&d.address);
                if self.saved_filters.is_none() || self.address!=d.address || d.dirac_active!=Some(true) {
                    ui.label(match d.dirac_active {
                        Some(true) => "A Dirac filter is currently active.",
                        Some(false) => "Dirac filtering is currently off.",
                        None => "Dirac filtering state was not reported.",
                    });
                }
                if let Some(native) = d.dirac_interface.filter(|n|n.version==2) {
                    let active=self.native_endpoint.as_ref().is_some_and(|(a,_)|a==&d.address);
                    let action=if active {"Refresh amplifier capabilities"} else {"Read amplifier capabilities"};
                    ui.horizontal_wrapped(|ui|{
                        if ui.button(action).clicked(){ self.read_player(d.address,native.control_port); }
                        if !active && d.model=="M10" {design::caption(ui,"Includes saved Dirac filters");}
                    });
                }
            });
        }
        if let Some(d) = &self.native {

            ui.label(format!(
                "Native connection verified · {} speakers · {}",
                d.speakers, d.model
            ));
            if self.saved_filters.is_none() {
                for slot in d.slots.iter().filter(|s|s.index<nad_filters::USER_SLOTS && !s.name.is_empty()) {
                    ui.label(format!("Saved filter · {}", slot.name));
                }
            }
            if let Some(m) = &d.measurement {
                if let Some(s) = m.log_sweeps.iter().find(|s| s.variant == 0) {
                    ui.label(format!(
                        "Network measurement signal available · {:.1} seconds · {:.0} Hz to {:.0} Hz",
                        s.samples as f64 / s.sample_rate as f64, s.start_hz, s.end_hz
                    ));
                    ui.label("Network playback is under verification. No test signal is played when reading capabilities.");
                }
            }
        }
        self.draw_saved_filters(ui);
        });
        ui.add_space(6.);
        design::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                design::section(ui,Symbol::Mic,"Audio devices","Choose the microphone and stereo output for local measurements.");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                    if ui.button("Refresh devices").clicked(){ self.refresh_audio(); }
                });
            });
            ui.separator();
            let old_input=self.input.clone();
            let old_output=self.output.clone();
            let old_channels=(self.input_channel,self.output_channels);
            selector(ui, "Microphone", "input", &mut self.input, &self.inputs);
            selector(ui, "Playback output", "output", &mut self.output, &self.outputs);
            if old_input!=self.input {self.input_channel=0;}
            if old_output!=self.output {self.output_channels=[0,1];}
            let inputs=self.inputs.iter().find(|d|d.name==self.input).map_or(0,|d|d.channels as usize);
            let outputs=self.outputs.iter().find(|d|d.name==self.output).map_or(0,|d|d.channels as usize);
            if self.input_channel>=inputs {self.input_channel=0;}
            if self.output_channels.iter().any(|ch| *ch>=outputs) {self.output_channels=[0,1];}
            if inputs>1 || outputs>=2 {
                ui.collapsing("Channel routing",|ui|{
                    ui.horizontal_wrapped(|ui|{
                        if inputs>1 {physical_channel(ui,"Microphone",&mut self.input_channel,inputs);}
                        if outputs>=2 {
                            physical_channel(ui,"Left output",&mut self.output_channels[0],outputs);
                            physical_channel(ui,"Right output",&mut self.output_channels[1],outputs);
                        }
                    });
                    if self.output_channels[0]==self.output_channels[1]{
                        ui.colored_label(ui.visuals().warn_fg_color,"Left and right outputs must be different.");
                    }
                });
            }
            if old_input!=self.input || old_output!=self.output || old_channels!=(self.input_channel,self.output_channels){self.reset_playback();}
            ui.separator();
            ui.horizontal_wrapped(|ui|{
                field_label(ui,"Input check");
                if ui.add_enabled(!self.input.is_empty(),egui::Button::new("Check microphone")).clicked() {
            let input = self.input.clone();
            let ch = self.input_channel;
            let rate = self
                .inputs
                .iter()
                .find(|d| d.name == input)
                .map(|d| d.sample_rate)
                .unwrap_or(48000);
            self.start("Checking microphone for two seconds…", move || {
                let r = audio::capture_with_action(&input, ch, rate, 2., || Ok(()))?;
                let message = if r.peak_db.is_finite() {
                    format!(
                        "Microphone captured {} samples at {} Hz · peak {:.1} dBFS · {}",
                        r.samples.len(),
                        r.sample_rate,
                        r.peak_db,
                        if r.clipped {
                            "clipped — reduce gain"
                        } else {
                            "no clipping"
                        }
                    )
                } else {
                    "Microphone stream works but captured silence. Check input gain.".into()
                };
                Ok(Done::Message(message))
            });
        }
                design::caption(ui,"2 seconds of recording, no playback");
            });
            ui.horizontal_wrapped(|ui|{
                field_label(ui,"Calibration");
                if ui.button("Load file…").clicked(){if let Some(path)=rfd::FileDialog::new().add_filter("Calibration text",&["txt","cal"]).pick_file(){match std::fs::read_to_string(path).map_err(anyhow::Error::from).and_then(|t|dsp::import_calibration(&t)){Ok(c)=>{self.session.calibration=c;self.invalidate();self.status="Microphone calibration loaded for raw captures. Imported Dirac graphs retain their processing.".into();},Err(e)=>self.error=Some(e.to_string())}}}
if !self.session.calibration.is_empty(){ui.label(format!("{} calibration points",self.session.calibration.len()));if ui.button("Remove").clicked(){self.session.calibration.clear();self.invalidate();}}});
            egui::CollapsingHeader::new("Routing and calibration tips").show(ui, |ui|{
                ui.label("Route the stereo output to the M10’s analogue or optical input. Check that left and right channels match your speakers. Each measurement plays left, then right.");
                ui.label("Without a calibration file, results include the microphone response. Imported Dirac graphs keep their original processing.");
            });
        });
        ui.add_space(6.);
        design::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                design::section(
                    ui,
                    Symbol::Folder,
                    "Dirac Live project",
                    "Import saved measurements without changing the original project.",
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Import measurements…").clicked() {
                        self.import_project();
                    }
                });
            });
        });
    }
    fn draw_measure(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Measure your room").heading().size(25.));
            ui.add_space(7.);
            let previous = self.route;
            for (route, name) in [
                (CaptureRoute::Mac, "Mac output"),
                (CaptureRoute::Network, "M10 network · experimental"),
                (CaptureRoute::Wav, "WAV files"),
            ] {
                ui.selectable_value(&mut self.route, route, name);
            }
            if self.route != previous {
                self.reset_playback();
            }
        });
        design::caption(
            ui,
            if self.route == CaptureRoute::Wav {
                "Select the microphone position, then import one speaker recording at a time."
            } else {
                "OpenWave measures left, then right. Keep the microphone still until both are recorded."
            },
        );
        ui.add_space(4.);
        self.draw_position_guide(ui);
        ui.add_space(6.);
        design::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match self.route {
                CaptureRoute::Wav => self.draw_wav_import(ui),
                CaptureRoute::Mac | CaptureRoute::Network => {
                    if self.route == CaptureRoute::Network && self.native.is_none() {
                        ui.label(
                            "In Set up, find your M10 and choose Read amplifier capabilities.",
                        );
                        return;
                    }
                    if self.input.is_empty()
                        || (self.route == CaptureRoute::Mac && self.output.is_empty())
                    {
                        ui.label("Choose a microphone and any required playback output in Set up.");
                        return;
                    }
                    if self.route == CaptureRoute::Network {
                        design::caption(
                            ui,
                            format!("{} · input {}", self.input, self.input_channel + 1),
                        );
                        ui.label(
                            "Start at low volume with existing correction and tone controls off.",
                        );
                        self.draw_network_measurement(ui);
                    } else {
                        self.draw_mac_capture(ui);
                    }
                }
            }
        });
        ui.add_space(4.);
        ui.collapsing("Listening area settings and microphone tips",|ui| {

                ui.horizontal_wrapped(|ui| {
                    ui.label("Listening width");
                    ui.add(egui::DragValue::new(&mut self.session.listening_area.width_cm).range(100. ..=400.).suffix(" cm"));
                    ui.label("Front / back offset");
                    ui.add(egui::DragValue::new(&mut self.session.listening_area.depth_cm).range(30. ..=100.).suffix(" cm"));
                    ui.label("High / low offset");
                    ui.add(egui::DragValue::new(&mut self.session.listening_area.height_cm).range(15. ..=60.).suffix(" cm"));
                });
                ui.small("Width is the spread of the outer microphone points. Offsets are measured from point 1. These dimensions are a placement guide, not a record of the exact microphone coordinates.");
            ui.label("Use a stand. Keep the microphone clear of cushions, walls and the sofa back. Include space just outside the sofa where practical. Point an omnidirectional microphone upward with its matching 90° calibration file, following the microphone maker’s instructions. Keep the room quiet during each sweep.");
        });
        if !self.session.measurements.is_empty() {
            ui.add_space(6.);
            design::card(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.measurement_list(ui);
            });
        }
    }
    fn draw_sweep_settings(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.route==CaptureRoute::Mac {
                ui.label("Sweep duration");
                if ui.add(egui::DragValue::new(&mut self.seconds).range(2. ..=30.).suffix(" s")).changed(){self.play_ack=false;}
            }
            ui.label("Sample rate");
            egui::ComboBox::from_id_salt("rate")
                .selected_text(self.session.sample_rate.to_string())
                .show_ui(ui, |ui| {
                    for rate in [44100, 48000, 96000] {
                        if self.session.low_hz>=rate as f64*0.45 {continue;}
                        if ui
                            .selectable_value(&mut self.session.sample_rate, rate, rate.to_string())
                            .changed()
                        {
                            if self.session.high_hz>rate as f64*0.45 {
                                self.session.high_hz=rate as f64*0.45;
                                self.status=format!("Upper correction limit adjusted to {:.0} Hz for the new sample rate.",self.session.high_hz);
                            }
                            self.play_ack = false;
                            self.invalidate();
                        }
                    }
                });
        });
    }
    fn draw_mac_capture(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            design::caption(
                ui,
                format!(
                    "{} (input {})  →  {} (outputs {}, {})",
                    self.input,
                    self.input_channel + 1,
                    self.output,
                    self.output_channels[0] + 1,
                    self.output_channels[1] + 1
                ),
            );
        });
        if self
            .outputs
            .iter()
            .find(|d| d.name == self.output)
            .is_none_or(|d| {
                self.output_channels
                    .iter()
                    .any(|ch| *ch >= d.channels as usize)
            })
        {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Select a stereo output and check channel routing in Set up.",
            );
            return;
        }
        if self.output_channels[0] == self.output_channels[1] {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Choose different left and right output channels in Set up.",
            );
            return;
        }
        ui.label("Turn off existing correction and tone controls before measuring.");
        let start = ui
            .horizontal_wrapped(|ui| {
                ui.checkbox(
                    &mut self.play_ack,
                    "This output feeds my amplifier and the volume is low",
                );
                design::primary(
                    ui,
                    &format!("Measure point {}", self.placement.number()),
                    self.play_ack,
                )
                .clicked()
            })
            .inner;
        egui::CollapsingHeader::new(format!(
            "Sweep settings · {:.1} s · {} Hz",
            self.seconds, self.session.sample_rate
        ))
        .id_salt("sweep")
        .show(ui, |ui| self.draw_sweep_settings(ui));
        if start {
            let input = self.input.clone();
            let output = self.output.clone();
            let ic = self.input_channel;
            let output_channels = self.output_channels;
            let rate = self.session.sample_rate;
            let seconds = self.seconds;
            let placement = self.placement;
            let pos = measurement::next_take(&self.session.measurements);
            let cancel = self.cancel.clone();
            self.measuring_pair = true;
            self.start_with_progress(
                "Measuring both speakers at this position…",
                move |progress| {
                    audio::validate_stereo_output(&output, output_channels, rate)?;
                    let sweep = dsp::sweep(&dsp::SweepConfig {
                        sample_rate: rate,
                        seconds,
                        start_hz: 20.,
                        end_hz: 20000_f64.min(rate as f64 * 0.45),
                        level_db: -30.,
                    })?;
                    let pair = measurement::capture_pair(
                        placement,
                        pos,
                        &cancel,
                        |ch| {
                            let captured = audio::measure_cancellable(
                                &input,
                                ic,
                                &output,
                                output_channels[ch],
                                &sweep,
                                rate,
                                &cancel,
                            )?;
                            anyhow::ensure!(
                                !captured.clipped,
                                "Microphone clipped; lower the M10 volume or microphone gain"
                            );
                            anyhow::ensure!(
                                captured.peak_db > -65.,
                                "Recorded signal was too quiet; check routing and gain"
                            );
                            let points = dsp::analyze(&sweep, &captured.samples, rate)?;
                            Ok(Measurement {
                                channel: ch,
                                position: pos,
                                points,
                                source: "OpenWave local sweep capture".into(),
                                included: true,
                                calibration_applied: false,
                                placement: Some(placement),
                            })
                        },
                        |ch| {
                            let _ = progress.send(Ok(Done::Progress(format!(
                                "Measuring {} · {} of 2 · keep the microphone still",
                                speaker_name(ch),
                                ch + 1
                            ))));
                        },
                    );
                    Ok(Done::Measurements(pair))
                },
            );
        }
    }
    fn draw_wav_import(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.heading(format!("Import at point {}", self.placement.number()));
            ui.label("Recorded speaker");
            speaker_selector(
                ui,
                &mut self.wav_channel,
                self.session
                    .measurements
                    .iter()
                    .map(|m| m.channel)
                    .max()
                    .unwrap_or(1)
                    .max(1),
            );
        });
        design::caption(ui,"Choose the original sweep, then the full recording including the decay. Both files must match the session rate.");
        self.draw_sweep_settings(ui);
        ui.horizontal(|ui| {
            if ui.button("Analyze recording…").clicked() {
                if let Some(reference) = rfd::FileDialog::new()
                    .set_title("Select original reference sweep WAV")
                    .add_filter("WAV", &["wav"])
                    .pick_file()
                {
                    if let Some(recording) = rfd::FileDialog::new()
                        .set_title("Select full microphone recording WAV")
                        .add_filter("WAV", &["wav"])
                        .pick_file()
                    {
                        let rate = self.session.sample_rate;
                        let ch = self.wav_channel;
                        let placement = self.placement;
                        let pos = self
                            .session
                            .measurements
                            .iter()
                            .filter(|m| m.channel == ch)
                            .map(|m| m.position)
                            .max()
                            .map_or(0, |p| p + 1);
                        self.start("Analyzing recorded sweep…", move || {
                            let x = audio::read_wav(&reference)?;
                            let y = audio::read_wav(&recording)?;
                            anyhow::ensure!(
                                x.sample_rate == y.sample_rate && x.sample_rate == rate,
                                "WAV sample rates must match session rate"
                            );
                            anyhow::ensure!(
                                !y.clipped,
                                "Recording clipped; do not design a filter from it"
                            );
                            Ok(Done::Measurement(Measurement {
                                channel: ch,
                                position: pos,
                                points: dsp::analyze(&x.samples, &y.samples, rate)?,
                                source: "Imported WAV reference + recording".into(),
                                included: true,
                                calibration_applied: false,
                                placement: Some(placement),
                            }))
                        });
                    }
                }
            }
        });
        ui.collapsing("Create a reference sweep", |ui| {
            ui.horizontal(|ui| {
                ui.label("Sweep duration");
                ui.add(
                    egui::DragValue::new(&mut self.seconds)
                        .range(2. ..=30.)
                        .suffix(" s"),
                );
                if ui.button("Save reference sweep…").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_file_name("sweep.wav")
                        .save_file()
                    {
                        let rate = self.session.sample_rate;
                        let seconds = self.seconds;
                        self.start("Saving reference sweep…", move || {
                            let x = dsp::sweep(&dsp::SweepConfig {
                                sample_rate: rate,
                                seconds,
                                start_hz: 20.,
                                end_hz: 20000_f64.min(rate as f64 * 0.45),
                                level_db: -30.,
                            })?;
                            audio::write_wav(&path, &x, rate)?;
                            Ok(Done::Message(format!("Saved {}", path.display())))
                        });
                    }
                }
            });
        });
        design::caption(
            ui,
            "Separate recording and playback clocks may affect the result.",
        );
    }
    fn draw_network_measurement(&mut self, ui: &mut egui::Ui) {
        let Some(native) = self.native.as_ref() else {
            ui.label("For measurement over Wi-Fi or Ethernet, read amplifier capabilities in Set up first.");
            return;
        };
        let p = match nad_stimulus::plan(native, 0).and_then(|p| {
            nad_stimulus::plan(native, 1)?;
            Ok(p)
        }) {
            Ok(p) => p,
            Err(e) => {
                ui.label(format!("Network measurement unavailable: {e}"));
                return;
            }
        };
        let Some((address, port)) = self.native_endpoint.clone() else {
            return;
        };
        let mic_rate = self
            .inputs
            .iter()
            .find(|d| d.name == self.input)
            .map(|d| d.sample_rate);
        design::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(format!("M10 at {address} · {:.1} seconds per speaker. This Mac records the microphone.",p.sequence_seconds));
            ui.label("Playback and amplifier-state restoration still need a live validation test. Keep other calibration apps closed. Raw audio is saved locally so the result can be checked.");
            if !mic_rate.is_some_and(|r|(8000..=192000).contains(&r)) {
                ui.label("Choose a microphone with a supported sample rate in Set up.");
                return;
            }
            ui.checkbox(&mut self.network_ack,"My speakers are ready and the M10 volume is set low");
            if ui.add_enabled(self.network_ack,egui::Button::new("Choose recording folder and measure…")).clicked() {
                if let Some(folder) = rfd::FileDialog::new().set_title("Choose a folder for both microphone recordings").pick_folder() {
                    let input=self.input.clone();let mic=self.input_channel;let placement=self.placement;
                    let rate=mic_rate.unwrap();
                    let pos=measurement::next_take(&self.session.measurements);
                    let capture_id = uuid::Uuid::new_v4();
                    let cancel=self.cancel.clone();
                    self.measuring_pair = true;
                    self.start_with_progress("Measuring both speakers over the network…",move |progress| {
                        let pair = measurement::capture_pair(placement, pos, &cancel, |ch| {
                        let path = folder.join(format!("m10-point-{}-{}-{}.wav", placement.number(), capture_id, if ch == 0 { "left" } else { "right" }));
                        let mut played=None;
                        let captured=audio::capture_with_action(&input,mic,rate,2.,|| {
                            played=Some(nad_stimulus::play_log_sweep(&address,port,ch as u32,cancel.clone())?); Ok(())
                        })?;
                        audio::write_wav(&path,&captured.samples,captured.sample_rate)?;
                        anyhow::ensure!(!captured.clipped,"Recording clipped. Lower the M10 volume; the raw recording has been saved.");
                        anyhow::ensure!(captured.peak_db > -65.,"Recording is too quiet; the raw recording has been saved for checking.");
                        let reference=nad_stimulus::reference(&played.context("Native playback did not return its waveform profile")?)?;
                        let reference=resample::resample_reference(&reference,48000,rate)?;
                        let points=dsp::analyze(&reference,&captured.samples,rate)?;
                        Ok(Measurement {channel:ch,position:pos,points,source:format!("M10 native sweep estimate; raw audio: {}",path.display()),included:false,calibration_applied:false,placement:Some(placement)})
                        }, |ch| {
                            let _ = progress.send(Ok(Done::Progress(format!("Measuring {} over the network · {} of 2 · keep the microphone still", speaker_name(ch), ch + 1))));
                        });
                        Ok(Done::Measurements(pair))
                    });
                }
            }
            ui.small("Review new network responses below and check the ones to include in the average.");
        });
    }
    fn select_next_placement(&mut self) {
        if let Some(p) = Placement::ALL
            .into_iter()
            .find(|p| !measurement::position_complete(&self.session.measurements, *p))
        {
            self.placement = p;
            if p != Placement::Main {
                self.high_plane = p.axes()[2] > 0.;
            }
        }
    }
    fn draw_position_guide(&mut self, ui: &mut egui::Ui) {
        design::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let states = Placement::ALL.map(|p| measurement::position_state(&self.session.measurements,p));
            let complete = states.iter().filter(|s|s.complete()).count();
            ui.horizontal_wrapped(|ui| {
                ui.heading("Listening area");
                design::caption(ui,format!("{complete} of 13 positions recorded"));
                if complete>0 {
                    ui.add(egui::ProgressBar::new(complete as f32/13.).desired_width(110.).desired_height(5.));
                }
                ui.add_space(8.);
                let changed = ui.selectable_value(&mut self.high_plane, true, "High positions").changed()
                    | ui.selectable_value(&mut self.high_plane, false, "Low positions").changed();
                if changed && self.placement != Placement::Main {
                    let [x, y, _] = self.placement.axes();
                    self.placement = Placement::ALL.into_iter().find(|p| {
                        let [px, py, z] = p.axes();
                        px == x && py == y && (z > 0.) == self.high_plane && z != 0.
                    }).unwrap();
                }
            });
            if states.iter().any(|s|*s!=PositionState::Empty) {
                ui.horizontal(|ui|{
                design::key(ui,design::BLUE,"Selected");
                if states.contains(&PositionState::Included) {design::key(ui,design::GREEN,"Included");}
                if states.contains(&PositionState::Review) {design::key(ui,ui.visuals().warn_fg_color,"Review");}
                if states.iter().any(|s| matches!(s,PositionState::LeftOnly|PositionState::RightOnly)) {design::key(ui,design::PARTIAL,"Incomplete");}
            });
            }
            ui.columns(2, |cols| {
                design::sofa_map(&mut cols[0], &mut self.placement, self.high_plane, &states);
                design::elevation(&mut cols[1], self.placement, self.session.listening_area.height_cm, self.session.listening_area.depth_cm);
            });
            ui.separator();
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("guide_point").width(295.).selected_text(format!("{} · {}", self.placement.number(), self.placement.label())).show_ui(ui, |ui| {
                    for p in Placement::ALL {
                        if ui.selectable_value(&mut self.placement, p, format!("{} · {}", p.number(), p.label())).changed() && p != Placement::Main { self.high_plane = p.axes()[2] > 0.; }
                    }
                });
                if let Some(next)=Placement::ALL.into_iter().find(|p|!states[p.number()-1].complete()) {
                    if next!=self.placement && ui.button(format!("Go to point {}",next.number())).clicked(){self.select_next_placement();}
                }
            });
            let [x, y, z] = self.session.listening_area.offsets(self.placement);
            if self.placement == Placement::Main {
                ui.label("Place the microphone at seated ear level.");
            } else {
                let horizontal = if x == 0. { "centred".into() } else { format!("{:.0} cm to your {}", x.abs(), if x < 0. { "left" } else { "right" }) };
                ui.label(format!("Relative to your main seat · {horizontal} · {:.0} cm {} · {:.0} cm {} ear level", y.abs(), if y < 0. { "toward the speakers" } else { "away from the speakers" }, z.abs(), if z > 0. { "above" } else { "below" }));
            }
            match states[self.placement.number()-1] {
                PositionState::Empty => (),
                PositionState::Included => design::caption(ui,"Both speakers included. Recording again keeps the previous takes."),
                PositionState::Review => design::caption(ui,"Both speakers recorded. Review excluded responses below before using them."),
                partial => {
                    let missing=if partial==PositionState::LeftOnly {"Right"} else {"Left"};
                    design::caption(ui,format!("{missing} response missing. A live retry records both speakers and keeps existing takes."));
                }
            }
        });
    }
    fn measurement_list(&mut self, ui: &mut egui::Ui) {
        if std::mem::take(&mut self.jump_to_responses) {
            ui.scroll_to_cursor(Some(egui::Align::Min));
        }
        ui.heading(format!(
            "Review responses · {}",
            self.session.measurements.len()
        ));
        design::caption(
            ui,
            "Checked responses contribute to each speaker’s average.",
        );
        if self
            .session
            .measurements
            .iter()
            .any(|m| m.placement.is_none())
        {
            design::caption(ui, "Assign imported responses only to positions you know.");
        }
        let mut delete = None;
        let mut changed = false;
        egui::ScrollArea::vertical()
            .max_height(220.)
            .show(ui, |ui| {
                for (i, m) in self.session.measurements.iter_mut().enumerate() {
                    ui.push_id(i, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            changed |= ui
                                .checkbox(
                                    &mut m.included,
                                    format!(
                                        "{} · take {}",
                                        speaker_name(m.channel),
                                        m.position + 1
                                    ),
                                )
                                .changed();
                            egui::ComboBox::from_id_salt("placement")
                                .width(230.)
                                .selected_text(m.placement.map_or_else(
                                    || "Assign a position…".into(),
                                    |p| format!("{} · {}", p.number(), p.label()),
                                ))
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut m.placement, None, "Unassigned");
                                    for p in Placement::ALL {
                                        ui.selectable_value(
                                            &mut m.placement,
                                            Some(p),
                                            format!("{} · {}", p.number(), p.label()),
                                        );
                                    }
                                });
                            ui.label(
                                RichText::new(if m.included {
                                    "Included"
                                } else {
                                    "Excluded / review"
                                })
                                .small()
                                .color(if m.included {
                                    design::GREEN
                                } else {
                                    ui.visuals().warn_fg_color
                                }),
                            )
                            .on_hover_text(&m.source);
                            if ui.small_button("Remove").clicked() {
                                delete = Some(i)
                            }
                        });
                    });
                }
            });
        if let Some(i) = delete {
            self.session.measurements.remove(i);
            changed = true;
        }
        if changed {
            self.invalidate();
        }
    }
    fn included_channels(&self) -> BTreeSet<usize> {
        self.session
            .measurements
            .iter()
            .filter(|m| m.included)
            .map(|m| m.channel)
            .collect()
    }

    fn draw_curve(&mut self, ui: &mut egui::Ui) {
        design::intro(
            ui,
            "Shape sound",
            "One target applies to all speakers. Each speaker keeps its own measured response.",
        );
        self.draw_presets(ui);
        ui.add_space(6.);
        let channels = self.included_channels();
        if channels.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.heading("Target curve");
                if self.session.measurements.is_empty() {
                    design::caption(ui, "You can edit and export a target before measuring.");
                    if ui.button("Import measurements…").clicked() {
                        self.import_project();
                    }
                } else {
                    design::caption(ui, "All responses are excluded.");
                    if ui.button("Review responses").clicked() {
                        self.jump_to_responses = true;
                        self.tab = 1;
                    }
                }
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.heading("Frequency response");
                design::caption(ui, "Select a line in the legend to hide or show it.");
            });
            self.averages.retain(|ch, _| channels.contains(ch));
            for ch in channels {
                if let std::collections::btree_map::Entry::Vacant(entry) = self.averages.entry(ch) {
                    match self.session.average(ch) {
                        Ok(points) => {
                            entry.insert(points);
                        }
                        Err(error) => {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                format!("{} · {error}", speaker_name(ch)),
                            );
                        }
                    }
                }
            }
        }
        let target =
            PlotPoints::from_iter(self.session.target.iter().map(|p| [p.hz.log10(), p.db]));

        let mut pointer = None;
        let response = Plot::new("response")
            .height((ui.ctx().screen_rect().height() - 570.).clamp(200., 310.))
            .allow_drag(!self.plot_edit)
            .include_x(20f64.log10())
            .include_x(20000f64.log10())
            .include_y(-15.)
            .include_y(15.)
            .legend(egui_plot::Legend::default())
            .x_axis_label("Frequency (Hz)")
            .x_axis_formatter(|mark, _| {
                let hz = 10f64.powf(mark.value);
                if hz >= 1000. {
                    format!("{:.0}k", hz / 1000.)
                } else {
                    format!("{hz:.0}")
                }
            })
            .label_formatter(|name, p| format!("{name}\n{:.0} Hz · {:.1} dB", 10f64.powf(p.x), p.y))
            .y_axis_label("Relative dB")
            .show(ui, |p| {
                for (&channel, measured) in &self.averages {
                    let mut line = Line::new(PlotPoints::from_iter(
                        measured.iter().map(|x| [x.hz.log10(), x.db]),
                    ))
                    .name(speaker_name(channel))
                    .width(1.5_f32);
                    line = match channel {
                        0 => line.color(Color32::from_rgb(14, 161, 146)),
                        1 => line.color(Color32::from_rgb(170, 107, 211)),
                        _ => line,
                    };
                    p.line(line);
                }
                p.line(
                    Line::new(target)
                        .name("Target")
                        .color(design::BLUE)
                        .width(2.5_f32),
                );
                if let Some(preset) = self.preset_preview {
                    p.line(
                        Line::new(PlotPoints::from_iter(
                            preset.points().iter().map(|x| [x.hz.log10(), x.db]),
                        ))
                        .name("Preset preview · not applied")
                        .color(Color32::from_rgb(192, 120, 30))
                        .width(2_f32),
                    );
                }
                p.points(
                    Points::new(PlotPoints::from_iter(
                        self.session.target.iter().map(|x| [x.hz.log10(), x.db]),
                    ))
                    .radius(4_f32)
                    .color(design::BLUE),
                );
                p.vline(egui_plot::VLine::new(self.session.low_hz.log10()).color(Color32::GRAY));
                p.vline(egui_plot::VLine::new(self.session.high_hz.log10()).color(Color32::GRAY));
                pointer = p.pointer_coordinate();
            });
        if self.plot_edit && response.response.clicked() {
            if let Some(p) = pointer {
                let hz = 10f64.powf(p.x);
                if (20. ..=20000.).contains(&hz) && p.y.is_finite() {
                    let db = p.y.clamp(-20., 12.);
                    if let Some(existing) = self
                        .session
                        .target
                        .iter_mut()
                        .find(|x| (x.hz / hz).ln().abs() < 0.01)
                    {
                        existing.db = db;
                    } else {
                        self.session.target.push(Point { hz, db });
                    }
                    self.session.target.sort_by(|a, b| a.hz.total_cmp(&b.hz));
                    self.previous_target = None;
                    self.preset_preview = None;
                    self.invalidate();
                }
            }
        }
        ui.checkbox(
            &mut self.plot_edit,
            "Edit target · click the graph to add a point",
        );
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label("Correction from");
            changed |= ui
                .add(
                    egui::DragValue::new(&mut self.session.low_hz)
                        .range(10. ..=(self.session.high_hz - 1.))
                        .suffix(" Hz"),
                )
                .changed();
            ui.label("to");
            changed |= ui
                .add(
                    egui::DragValue::new(&mut self.session.high_hz)
                        .range(
                            (self.session.low_hz + 1.)
                                ..=20000_f64.min(self.session.sample_rate as f64 * 0.45),
                        )
                        .suffix(" Hz"),
                )
                .changed();
            ui.label("Maximum boost");
            changed |= ui
                .add(
                    egui::DragValue::new(&mut self.session.max_boost_db)
                        .range(0. ..=6.)
                        .suffix(" dB"),
                )
                .changed();
        });
        ui.small("Only the frequencies between the vertical lines are corrected. A bass target above zero may need boost; the boost limit can prevent reaching it.");
        if changed {
            self.invalidate();
        }
        let mut changed = false;
        egui::CollapsingHeader::new("Fine-tune target points & import a curve").show(ui, |ui| {
            ui.horizontal(|ui| {
                egui::ScrollArea::vertical()
                    .min_scrolled_height(150.)
                    .max_height(150.)
                    .show(ui, |ui| {
                        let mut del = None;
                        egui::Grid::new("curve_points")
                            .striped(true)
                            .show(ui, |ui| {
                                ui.label("Frequency");
                                ui.label("Target level");
                                ui.label("");
                                ui.end_row();
                                for (i, p) in self.session.target.iter_mut().enumerate() {
                                    changed |= ui
                                        .add(
                                            egui::DragValue::new(&mut p.hz)
                                                .range(10. ..=22000.)
                                                .suffix(" Hz"),
                                        )
                                        .changed();
                                    changed |= ui
                                        .add(
                                            egui::DragValue::new(&mut p.db)
                                                .range(-30. ..=12.)
                                                .suffix(" dB"),
                                        )
                                        .changed();
                                    if ui.small_button("×").clicked() {
                                        del = Some(i);
                                    }
                                    ui.end_row();
                                }
                            });
                        if let Some(i) = del {
                            if self.session.target.len() > 2 {
                                self.session.target.remove(i);
                                changed = true;
                            }
                        }
                    });
                ui.vertical(|ui| {
                    if ui.button("Add point").clicked() {
                        let hz = (1..2200)
                            .map(|i| i as f64 * 10.)
                            .find(|h| self.session.target.iter().all(|p| p.hz != *h))
                            .unwrap_or(1000.);
                        self.session.target.push(Point { hz, db: 0. });
                        changed = true;
                    }
                    if ui.button("Import target…").clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Dirac target", &["txt", "targetcurve"])
                            .pick_file()
                        {
                            match std::fs::read_to_string(path)
                                .map_err(anyhow::Error::from)
                                .and_then(|t| dsp::import_target(&t))
                            {
                                Ok((p, l, h)) => {
                                    self.session.target = p;
                                    self.session.low_hz = l;
                                    self.session.high_hz = h;
                                    changed = true;
                                }
                                Err(e) => self.error = Some(e.to_string()),
                            }
                        }
                    }
                });
            });
        });
        if changed {
            self.session.target.sort_by(|a, b| a.hz.total_cmp(&b.hz));
            self.previous_target = None;
            self.preset_preview = None;
            self.invalidate();
        }
    }
    fn draw_presets(&mut self, ui: &mut egui::Ui) {
        design::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.heading("Sound presets");
                let active = CurvePreset::ALL.into_iter().find(|p| p.matches(&self.session.target));
                design::caption(ui,format!("Current · {}", active.map_or("Custom curve", CurvePreset::name)));
            });
            let width = (ui.available_width() - ui.spacing().item_spacing.x * 4.) / 5.;
            ui.horizontal(|ui| {
                for preset in CurvePreset::ALL {
                    let active=preset.matches(&self.session.target);
                    let selected=self.preset_preview.map_or(active, |preview|preview==preset);
                    if design::preset_tile(ui, preset, selected, width) {
                        self.preset_preview = (!active).then_some(preset);
                    }
                }
            });
            if let Some(preset) = self.preset_preview {
                ui.label(preset.purpose());
                ui.horizontal(|ui| {
                    if design::primary(ui, &format!("Use {}", preset.name()), true).clicked() {
                        self.previous_target = Some(self.session.target.clone());
                        self.session.target = preset.points();
                        self.preset_preview = None;
                        self.invalidate();
                        self.status = format!("{} target applied to both speakers. Correction range and boost limits kept.", preset.name());
                    }
                    if ui.button("Cancel preview").clicked() { self.preset_preview = None; }
                });
            } else {
                design::caption(ui,"Select a preset to preview it on the graph before applying it.");
            }
            if self.previous_target.is_some() && ui.small_button("Undo last preset").clicked() {
                self.session.target = self.previous_target.take().unwrap();
                self.preset_preview = None;
                self.invalidate();
                self.status = "Previous target restored.".into();
            }
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.label("Correction range");
                let full = 20000_f64.min(self.session.sample_rate as f64 * 0.45);
                let (low,high)=(self.session.low_hz,self.session.high_hz);
                for (name,limit) in [("Bass only",500.),("Full range",full)] {
                    let active=low==30. && high==limit;
                    if ui.selectable_label(active,name).clicked() && !active {
                        self.session.low_hz=30.;
                        self.session.high_hz=limit;
                        self.invalidate();
                    }
                }
                let custom=low!=30. || (high!=500. && high!=full);
                design::caption(ui,format!("{}{low:.0} – {high:.0} Hz", if custom {"Custom · "} else {""}));
            });
        });
    }
    fn draw_export(&mut self, ui: &mut egui::Ui) {
        design::intro(
            ui,
            "Export",
            "Prepare a stereo filter for the M10, save a Dirac Live target or export local FIR files.",
        );
        if let Some(preview) = self.preset_preview {
            design::note(
                ui,
                "Unapplied preview",
                &format!(
                    "{} is still a preview. Apply it in Shape sound or keep the current target.",
                    preview.name()
                ),
            );
            ui.horizontal(|ui| {
                if ui.button("Return to Shape sound").clicked() {
                    self.tab = 2;
                }
                if ui.button("Keep current target").clicked() {
                    self.preset_preview = None;
                }
            });
            return;
        }
        let target = CurvePreset::ALL
            .into_iter()
            .find(|p| p.matches(&self.session.target))
            .map_or("Custom", CurvePreset::name);
        let summary = format!(
            "{target} · {:.0} – {:.0} Hz",
            self.session.low_hz, self.session.high_hz
        );
        self.draw_native_package(ui);
        ui.add_space(6.);
        design::card(ui).show(ui,|ui|{
            ui.set_width(ui.available_width());
            ui.horizontal(|ui|design::section(ui,Symbol::Curve,"Dirac Live target",&summary));
            ui.separator();
            ui.label("Load the target for each speaker group in Dirac Live, then calculate and export to an M10 filter slot.");
            ui.horizontal(|ui|{
                if design::primary(ui,"Export target curve…",true).clicked(){if let Some(path)=rfd::FileDialog::new().set_file_name("openroom-target.txt").save_file(){match dsp::export_target(&self.session.target,self.session.low_hz,self.session.high_hz).and_then(|t|{std::fs::write(&path,t)?;Ok(())}){Ok(())=>self.status=format!("Saved {}. Load it in Dirac Live to transfer.",path.display()),Err(e)=>self.error=Some(e.to_string())}}}
if ui.button("Open installed Dirac Live").clicked(){self.start("Opening Dirac Live…",||{let s=std::process::Command::new("/usr/bin/open").args(["-a","DiracLive"]).status()?;anyhow::ensure!(s.success(),"Could not open Dirac Live");Ok(Done::Message("Dirac Live opened. Load your saved project and exported target.".into()))});}});});
        ui.add_space(6.);
        design::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                design::section(
                    ui,
                    Symbol::Audio,
                    "Local FIR filters",
                    "Save a separate WAV for each speaker to use in a software convolver.",
                )
            });
            ui.separator();
            let channels = self.included_channels();
            if channels.is_empty() {
                if self.session.measurements.is_empty() {
                    design::caption(ui, "A filter needs measured responses.");
                    if ui.button("Measure your room").clicked() {
                        self.tab = 1;
                    }
                } else {
                    design::caption(ui, "All responses are excluded.");
                    if ui.button("Review responses").clicked() {
                        self.jump_to_responses = true;
                        self.tab = 1;
                    }
                }
            }
            let pending: Vec<_> = channels
                .iter()
                .copied()
                .filter(|ch| !self.filters.contains_key(ch))
                .collect();
            if !pending.is_empty() {
                let label = match pending.as_slice() {
                    [0, 1] => "Calculate both filters".into(),
                    [only] => format!(
                        "Calculate filter for {}",
                        speaker_name(*only).to_lowercase()
                    ),
                    _ => format!("Calculate {} filters", pending.len()),
                };
                if ui.button(label).clicked() {
                    let session = self.session.clone();
                    self.start("Calculating filters…", move || {
                        Self::calculate_filters(&session, pending)
                    });
                }
            }
            for channel in channels {
                if self.filters.contains_key(&channel) {
                    ui.push_id(channel, |ui| self.draw_fir_row(ui, channel));
                }
            }
        });
    }

    fn calculate_filters(session: &Session, channels: Vec<usize>) -> Result<Done> {
        session.validate()?;
        let mut filters = BTreeMap::new();
        let mut errors = Vec::new();
        for channel in channels {
            match session.average(channel).and_then(|avg| {
                dsp::design_filter(
                    &avg,
                    &session.target,
                    session.sample_rate,
                    4097,
                    session.low_hz,
                    session.high_hz,
                    session.max_boost_db,
                )
            }) {
                Ok(filter) => {
                    filters.insert(channel, filter);
                }
                Err(error) => errors.push(format!("{} · {error}", speaker_name(channel))),
            }
        }
        Ok(Done::Filters(filters, errors))
    }

    fn draw_fir_row(&mut self, ui: &mut egui::Ui, channel: usize) {
        ui.horizontal_wrapped(|ui| {
            field_label(ui, &speaker_name(channel));
            if let Some(filter) = self.filters.get(&channel) {
                let rate = self.session.sample_rate;
                design::caption(
                    ui,
                    format!(
                        "{} taps · {} Hz · {:.1} ms delay",
                        filter.len(),
                        rate,
                        (filter.len() - 1) as f64 * 500. / rate as f64
                    ),
                );
                if ui.button("Save FIR WAV…").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_file_name(format!("speaker-{}-fir.wav", channel + 1))
                        .save_file()
                    {
                        let f = filter.clone();
                        self.start("Saving FIR…", move || {
                            audio::write_wav(&path, &f, rate)?;
                            Ok(Done::Message(format!("Saved {}", path.display())))
                        });
                    }
                }
            }
        });
    }
    fn draw_native_level(&mut self, ui: &mut egui::Ui) {
        let old = self.session.native_trim_limit_db;
        let mut limit = old;
        ui.horizontal_wrapped(|ui| {
            field_label(ui, "Playback level");
            if ui
                .selectable_label(limit.is_none(), "Full correction")
                .clicked()
            {
                limit = None;
            }
            if ui
                .selectable_label(limit.is_some(), "Level priority")
                .clicked()
            {
                limit.get_or_insert(6.);
            }
            if let Some(db) = &mut limit {
                ui.label("Max. attenuation");
                ui.add(
                    egui::DragValue::new(db)
                        .speed(0.1)
                        .range(3. ..=12.)
                        .suffix(" dB"),
                );
            }
        });
        if limit != old {
            self.session.native_trim_limit_db = limit;
            self.native_package = None;
            self.transfer_ack = false;
        }
        if limit.is_some() {
            ui.small("A lower limit preserves more volume and can reduce EQ depth. Both speakers share peak protection.");
        } else {
            ui.small("Uses the full EQ curve and reduces playback level as needed to protect against peaks.");
        }
    }

    fn draw_filter_name(&mut self, ui: &mut egui::Ui) -> bool {
        let placeholder = self.session.default_filter_name();
        let edited = ui
            .horizontal_wrapped(|ui| {
                field_label(ui, "Filter name");
                ui.add(
                    egui::TextEdit::singleline(&mut self.session.native_filter_name)
                        .id_salt("m10_filter_name")
                        .hint_text(placeholder)
                        .margin(egui::Margin::symmetric(9., 6.))
                        .desired_width(320.),
                )
                .on_hover_text("Shown in BluOS. Clear this field to use the suggested name.")
                .changed()
            })
            .inner;
        if edited {
            self.transfer_ack = false;
            if self.native_package.take().is_some() {
                self.status = "Filter name changed. Prepare the filter again to review it.".into();
            }
        }
        let name = self.session.filter_name();
        if let Err(e) = nad_transfer::validate_filter_name(name) {
            ui.colored_label(ui.visuals().error_fg_color, e.to_string());
            return false;
        }
        if self
            .native
            .as_ref()
            .is_some_and(|d| d.slots.iter().any(|s| s.name == name))
        {
            ui.small("Another filter already uses this name. A distinct name will make them easier to tell apart in BluOS.");
        }
        true
    }

    fn draw_native_package(&mut self, ui: &mut egui::Ui) {
        design::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (low, high) = (self.session.low_hz, self.session.high_hz);
            let mut manage=false;
            ui.horizontal_wrapped(|ui| {
                design::section(ui, Symbol::Audio, "Direct M10 transfer", "Experimental");
                if self.native_endpoint.is_some() {
                    manage=ui.button("Manage Dirac filters…").clicked();
                }
            });
            if manage {
                if let Some((address,port))=self.native_endpoint.clone(){
                    self.tab=0;
                    self.read_player(address,port);
                    return;
                }
            }
            ui.separator();
            let included=self.included_channels();
            if !included.contains(&0) || !included.contains(&1) {
                ui.label("Include a measurement for each speaker in Measure before preparing a stereo filter.");
                return;
            }
            if let Err(e) = native_dsp::validate_range(low, high, self.session.max_boost_db) {
                ui.label(e.to_string());
                if ui.button("Edit correction settings").clicked() { self.tab = 2; }
                return;
            }
            let limit32 = native_dsp::upper_limit(high, 32000);
            if high > limit32 {
                ui.label(format!("{low:.0}–{high:.0} Hz at 44.1 and 48 kHz · {low:.0}–{limit32:.0} Hz at 32 kHz"));
            } else {
                ui.label(format!("{low:.0}–{high:.0} Hz at 32, 44.1 and 48 kHz"));
            }
            if high > 500. {
                ui.small("The filter smooths the measured response over 1/6 octave in the mids and treble.");
            }
            self.draw_native_level(ui);
            let name_valid=self.draw_filter_name(ui);
            if let Some(metadata)=self.native.clone() {
                let mut empty=metadata.slots.iter().filter(|s|s.index<nad_filters::USER_SLOTS && s.name.is_empty() && s.filter_type_name.is_empty()).map(|s|s.index);
                let Some(first)=empty.next() else {
                    ui.label("No empty slots. Choose Manage Dirac filters to review saved filters.");
                    return;
                };
                if !metadata.slots.iter().any(|s|s.index==self.native_slot && s.name.is_empty() && s.filter_type_name.is_empty() && s.index<nad_filters::USER_SLOTS){
                    self.native_slot=first;
                    self.native_package=None;
                    self.transfer_ack=false;
                }
                if let Some((address,_))=&self.native_endpoint {ui.label(format!("{} · {address}",metadata.model));}
                ui.label("Preparing a preview sends nothing to your amplifier.");
                if empty.next().is_none() {
                    ui.label(format!("Empty slot candidate {first}"));
                } else {
                egui::ComboBox::from_id_salt("native_slot").selected_text(format!("Empty slot candidate {}",self.native_slot)).show_ui(ui,|ui| {
                    for slot in metadata.slots.iter().filter(|s|s.index<nad_filters::USER_SLOTS && s.name.is_empty() && s.filter_type_name.is_empty()) {
                        if ui.selectable_value(&mut self.native_slot,slot.index,format!("Empty slot candidate {}",slot.index)).changed() { self.native_package=None; self.transfer_ack=false; }
                    }
                });
                }
                ui.small("The mapping between these candidates and NAD’s visible slot labels has not been verified.");
                if ui.add_enabled(name_valid,egui::Button::new("Prepare stereo amplifier filter")).clicked() {
                    let s=self.session.clone();let slot=self.native_slot;
                    self.transfer_ack=false;
                    self.native_package=None;
                    self.start("Preparing stereo amplifier filters…",move || Ok(Done::Package(nad_transfer::prepare_session_package(&s,&metadata,slot,s.filter_name())?)));
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Go to Set up").clicked() { self.tab = 0; }
                    design::caption(ui, "Select your M10 and choose Read amplifier capabilities.");
                });
            }
            if let Some(package)=self.native_package.clone() {
                ui.label(format!("{} · {:.1} dB stereo attenuation",package.name,package.attenuation_db));
                if let Some(report) = &package.level_report {
                    let recovered = report.full_attenuation_db - package.attenuation_db;
                    if recovered > 0. {
                        ui.label(format!("{recovered:.1} dB less attenuation than full correction · {:.0}% EQ depth",100. * report.correction_strength));
                        ui.small("EQ depth scales the requested changes in dB. Actual listening levels depend on the audio and amplifier.");
                    } else {
                        ui.label("Full correction fits within the level limit.");
                    }
                }
                ui.label("Both speakers passed the offline filter checks at all three sample rates.");
                for speaker in 0..2 {
                    let models=package.model_summaries.iter().filter(|m|m.speaker==speaker).collect::<Vec<_>>();
                    let fit=models.iter().map(|m|m.filter_approximation_error_db).fold(0.,f64::max);
                    let residual=models.iter().map(|m|m.room_target_residual_db).fold(0.,f64::max);
                    ui.label(format!("{} · filter error {:.2} dB · predicted target gap up to {:.1} dB",speaker_name(speaker as usize),fit,residual));
                }
                ui.small("Gain limits and the correction boundaries can leave room-response dips unfilled. These values are predictions, not new speaker measurements.");
                if ui.button("Save amplifier filter preview…").clicked() {
                    if let Some(path)=rfd::FileDialog::new().set_file_name("openroom-m10-filter-preview.json").save_file() {
                        let preview=package.clone();
                        self.start("Saving amplifier filter preview…",move || {std::fs::write(&path,serde_json::to_vec_pretty(&preview)?)?;Ok(Done::Message(format!("Saved {}. No amplifier settings changed.",path.display())))});
                    }
                }
                ui.separator();
                ui.colored_label(ui.visuals().warn_fg_color, "Lower the volume before sending. The M10 may activate the new filter or leave a partial slot. Playback level is unverified.");
                ui.checkbox(&mut self.transfer_ack, format!("Allow one transfer of “{}” to the selected empty slot",package.name));
                let destination = self.native_endpoint.clone();
                if ui.add_enabled(self.transfer_ack && destination.is_some(),egui::Button::new("Send experimental filter to M10")).clicked() {
                    let (address,port)=destination.unwrap();
                    let session=self.session.clone();
                    let slot=package.slot;
                    let name=package.name.clone();
                    let cancel=self.cancel.clone();
                    self.transfer_ack=false;
                    self.start("Transferring the experimental M10 filter…",move || Ok(Done::Upload(nad_upload::upload_candidate(&address,port,&session,slot,&name,cancel)?)));
                }
            }
        });
    }
}
impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.render(ctx);
    }
}
impl App {
    fn render(&mut self, ctx: &egui::Context) {
        self.poll();
        if self.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.job.is_none() && !ctx.wants_keyboard_input() {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::O)) {
                self.open_session();
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) {
                self.save_session();
            }
        }
        let busy = self.job.is_some();
        if self.tab != 0 || busy {
            self.pending_removal = None;
        }
        let v = ctx.style().visuals.clone();
        let sidebar = if v.dark_mode {
            Color32::from_rgb(37, 38, 43)
        } else {
            Color32::from_rgb(233, 235, 240)
        };
        egui::SidePanel::left("workflow")
            .exact_width(214.)
            .resizable(false)
            .frame(egui::Frame::none().fill(sidebar).inner_margin(12.))
            .show(ctx, |ui| {
                ui.add_space(31.);
                ui.horizontal(|ui| {
                    let logo = self.logo.get_or_insert_with(|| {
                        let data = eframe::icon_data::from_png_bytes(include_bytes!(
                            "../assets/Sidebar.png"
                        ))
                        .unwrap();
                        ctx.load_texture(
                            "OpenWave",
                            egui::ColorImage::from_rgba_unmultiplied(
                                [data.width as usize, data.height as usize],
                                &data.rgba,
                            ),
                            Default::default(),
                        )
                    });
                    ui.image((logo.id(), egui::vec2(44., 44.)));
                    ui.label(RichText::new("OpenWave").heading().size(19.));
                });
                ui.add_space(16.);
                ui.horizontal(|ui| {
                    ui.add_space(5.);
                    design::caption(ui, "Session");
                });
                ui.spacing_mut().item_spacing.y = 3.;
                for (i, (icon, name)) in [
                    (Symbol::Setup, "Set up"),
                    (Symbol::Mic, "Measure"),
                    (Symbol::Curve, "Shape sound"),
                    (Symbol::Export, "Export"),
                ]
                .into_iter()
                .enumerate()
                {
                    if design::nav(ui, icon, name, self.tab == i) {
                        self.tab = i;
                    }
                }
                ui.add_space(20.);
                ui.separator();
                ui.add_space(9.);
                for (label, value) in [
                    ("Responses", self.session.measurements.len()),
                    (
                        "Included",
                        self.session
                            .measurements
                            .iter()
                            .filter(|m| m.included)
                            .count(),
                    ),
                ] {
                    ui.horizontal(|ui| {
                        ui.add_space(5.);
                        design::caption(ui, label);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_space(5.);
                            ui.label(value.to_string());
                        });
                    });
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    if design::nav(ui, Symbol::Help, "Guide & glossary", false) {
                        self.show_help = true;
                    }
                });
            });
        let bar = egui::Frame::none()
            .fill(v.panel_fill)
            .inner_margin(egui::Margin::symmetric(22., 12.));
        egui::TopBottomPanel::top("header")
            .frame(bar)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let size = egui::vec2(ui.available_width() - 330., 30.);
                    let (rect, drag) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
                    ui.allocate_new_ui(
                        egui::UiBuilder::new()
                            .max_rect(rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&self.session.name).heading().size(15.),
                                )
                                .truncate()
                                .sense(egui::Sense::hover()),
                            );
                        },
                    );
                    if drag.drag_started() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    if drag.double_clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(
                            !ctx.input(|i| i.viewport().maximized.unwrap_or(false)),
                        ));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("Appearance", |ui| {
                            for (label, preference) in [
                                ("Follow macOS", egui::ThemePreference::System),
                                ("Light", egui::ThemePreference::Light),
                                ("Dark", egui::ThemePreference::Dark),
                            ] {
                                if ui
                                    .selectable_label(
                                        ctx.options(|o| o.theme_preference) == preference,
                                        label,
                                    )
                                    .clicked()
                                {
                                    ctx.set_theme(preference);
                                    ui.close_menu();
                                }
                            }
                        });
                        if ui
                            .add_enabled(!busy, egui::Button::new("Save…"))
                            .on_hover_text("Save session  ⌘S")
                            .clicked()
                        {
                            self.save_session();
                        }
                        if ui
                            .add_enabled(!busy, egui::Button::new("Open…"))
                            .on_hover_text("Open session  ⌘O")
                            .clicked()
                        {
                            self.open_session();
                        }
                    });
                });
            });
        egui::TopBottomPanel::bottom("status")
            .frame(bar)
            .show(ctx, |ui| {
                if let Some(e) = self.error.clone() {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                        if ui.small_button("Dismiss").clicked() {
                            self.error = None;
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if busy {
                        ui.spinner();
                        if self.measuring_pair
                            && !self.cancel.load(Ordering::Relaxed)
                            && ui.button("Stop test").clicked()
                        {
                            self.cancel.store(true, Ordering::Relaxed);
                            self.status = if self.route == CaptureRoute::Network {
                                "Stopping the measurement and restoring amplifier settings…"
                            } else {
                                "Stopping measurement…"
                            }
                            .into();
                        }
                        if self.status == "Transferring the experimental M10 filter…"
                            && ui.button("Cancel transfer").clicked()
                        {
                            self.cancel.store(true, Ordering::Relaxed);
                            self.status = "Cancelling transfer. A partial slot may remain…".into();
                        }
                    }
                    let width = (ui.available_width() - if busy { 0. } else { 280. }).max(150.);
                    ui.allocate_ui_with_layout(
                        egui::vec2(width, 28.),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&self.status)
                                        .small()
                                        .color(design::secondary(ui)),
                                )
                                .wrap(),
                            );
                        },
                    );
                    if !busy {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let tab = self.tab;
                            if tab < 3
                                && design::primary(
                                    ui,
                                    [
                                        "Continue to measurement",
                                        "Continue to Shape sound",
                                        "Continue to export",
                                    ][tab],
                                    true,
                                )
                                .clicked()
                            {
                                self.tab += 1;
                            }
                            if tab > 0 && ui.button("Back").clicked() {
                                self.tab -= 1;
                            }
                        });
                    }
                });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(v.panel_fill))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("page", self.tab))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let margin = ((ui.available_width() - 940.) / 2.).max(26.);
                        egui::Frame::none()
                            .inner_margin(egui::Margin::symmetric(margin, 20.))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add_enabled_ui(!busy, |ui| match self.tab {
                                    0 => self.draw_devices(ui),
                                    1 => self.draw_measure(ui),
                                    2 => self.draw_curve(ui),
                                    _ => self.draw_export(ui),
                                });
                            });
                    });
            });
        egui::Window::new("Guide & glossary").open(&mut self.show_help).default_width(510.).max_height(ctx.screen_rect().height() - 130.).vscroll(true).resizable(false).show(ctx, |ui| {
            ui.heading("Four steps to shape your sound");
            ui.label("1. Set up your microphone and signal route, or import an existing Dirac Live project.");
            ui.label("2. Start at your main seat. Live measurement records both speakers in order. For WAV files, assign each recording to its speaker and position.");
            ui.label("3. In Shape sound, compare the speaker curves against the shared target. Apply your preferred preset and check the correction limits.");
            ui.label("4. Export the shared target for Dirac Live or calculate an individual FIR for each measured speaker.");
            ui.separator();
            for (term, meaning) in [("Target curve", "The frequency balance you want. It is a goal, not a measurement of the corrected room."), ("Hz · frequency", "Low frequencies are bass. Higher frequencies are mids and treble."), ("dB · relative level", "A higher value asks for more sound at that frequency. These graphs do not show calibrated loudness."), ("Correction range", "The part of the frequency spectrum the filter is allowed to change."), ("Maximum boost", "How much the filter can raise a weak frequency. A limit can keep deep dips below the target."), ("Included take", "A saved measurement used in the average. Excluded takes stay saved for review."), ("FIR / convolver", "A filter file and the software that applies it during playback.")] {
                ui.label(RichText::new(term).strong()); ui.label(meaning);
            }
            ui.hyperlink_to("Dirac placement guide ↗", "https://helpdesk.dirac.com/en/dirac-room-correction/In-what-order-should-I-measure-the-positions-cbe");
            ui.hyperlink_to("Dirac Live manual ↗", "https://helpdesk.dirac.com/en/dirac-live/Dirac-Live-User-Manual-1eb2");
        });
    }
}
fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.allocate_ui_with_layout(
        egui::vec2(134., 28.),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(134.);
            ui.label(text);
        },
    );
}

fn selector(
    ui: &mut egui::Ui,
    label: &str,
    id: &str,
    value: &mut String,
    devices: &[audio::AudioInput],
) {
    ui.horizontal(|ui| {
        field_label(ui, label);
        egui::ComboBox::from_id_salt(id)
            .selected_text(if value.is_empty() {
                "No device selected"
            } else {
                value.as_str()
            })
            .width(368.)
            .truncate()
            .show_ui(ui, |ui| {
                for d in devices {
                    ui.selectable_value(
                        value,
                        d.name.clone(),
                        format!(
                            "{} · {} channels · {} Hz",
                            d.name, d.channels, d.sample_rate
                        ),
                    );
                }
            });
    });
}
fn speaker_selector(ui: &mut egui::Ui, ch: &mut usize, max: usize) {
    egui::ComboBox::from_id_salt("speaker")
        .selected_text(speaker_name(*ch))
        .show_ui(ui, |ui| {
            for i in 0..=max.min(63) {
                ui.selectable_value(ch, i, speaker_name(i));
            }
        });
}

fn speaker_name(channel: usize) -> String {
    match channel {
        0 => "Left speaker".into(),
        1 => "Right speaker".into(),
        _ => format!("Speaker {}", channel + 1),
    }
}

fn physical_channel(ui: &mut egui::Ui, label: &str, channel: &mut usize, count: usize) {
    ui.label(label);
    let mut displayed = *channel + 1;
    if ui.add(egui::DragValue::new(&mut displayed).range(1..=count.min(64))).on_hover_text("Channel numbers start at 1. A mono microphone usually uses 1; stereo outputs usually use 1 for left and 2 for right. Check your interface routing.").changed() { *channel = displayed - 1; }
}
