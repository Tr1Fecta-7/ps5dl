//! The main window: connect to a PS5, add downloads, watch progress, manage the queue.
//! State and actions live here; drawing is in `view.rs`.

mod view;

use std::time::{Duration, Instant};

use gpui_kit::component::{
    button::ButtonVariant,
    h_flex,
    input::{InputEvent, InputState},
    notification::Notification,
    slider::{SliderEvent, SliderState},
    ActiveTheme, Icon, IconName, Placement, WindowExt,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use ps5dl_core::link::file_name_from_url;
use ps5dl_core::{parse_link, Job, Ps5, Status, Target, BEAT_TIMEOUT};

use crate::settings::Settings;
use crate::PAYLOAD;

const POLL: Duration = Duration::from_millis(1000);
const RETRY: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq)]
enum Conn {
    /// No IP entered yet, or the user hasn't pressed Connect.
    Idle,
    Connecting,
    Online,
    /// Was connected (or tried), and the last attempt failed.
    Offline(String),
}

/// Is the payload alive on the console, judging by its heartbeat?
#[derive(Clone, Copy, Debug, PartialEq)]
enum Runner {
    Unknown,
    Running,
    NotRunning,
}

pub struct Ps5dlApp {
    settings: Settings,

    host_input: Entity<InputState>,
    link_input: Entity<InputState>,
    name_input: Entity<InputState>,
    relink_input: Entity<InputState>,
    ftp_port_input: Entity<InputState>,
    loader_port_input: Entity<InputState>,
    dir_input: Entity<InputState>,
    conns_slider: Entity<SliderState>,
    /// Settings being edited in the settings sheet, applied on Save.
    draft_conns: u8,
    draft_insecure: bool,

    /// The save path was typed by hand, so don't overwrite it with suggestions.
    name_edited: bool,
    suggested_name: SharedString,

    conn: Conn,
    target: Option<Target>,
    generation: u64,
    _poller: Option<Task<()>>,
    refresh_jobs: bool,
    connected_at: Option<Instant>,

    status: Option<Status>,
    jobs: Vec<Job>,
    beat: Option<u64>,
    beat_changed: Option<Instant>,

    /// What the app is doing right now (disables the buttons).
    busy: Option<&'static str>,
    add_error: Option<String>,
    relink_job: Option<u32>,
    log_text: Option<String>,
    /// The IP popover in the title bar.
    pill_open: bool,

    _subscriptions: Vec<Subscription>,
}

/// A toast with its icon lined up with the first line of the message. (The
/// built-in ones pin the icon 18px from the top, which sits low on one line.)
fn toast(icon: IconName, color: Hsla, msg: SharedString) -> Notification {
    Notification::new().content(move |_, _, _| {
        h_flex()
            .items_start()
            .gap_3()
            .child(
                Icon::new(icon.clone())
                    .flex_none()
                    .size(px(16.))
                    .mt(px(2.))
                    .text_color(color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(13.5))
                    .line_height(px(20.))
                    .child(msg.clone()),
            )
            .into_any_element()
    })
}

fn input(
    window: &mut Window,
    cx: &mut Context<Ps5dlApp>,
    placeholder: &str,
    value: &str,
) -> Entity<InputState> {
    let placeholder = placeholder.to_string();
    let value = value.to_string();
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value)
    })
}

impl Ps5dlApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = Settings::load();
        let host_input = input(
            window,
            cx,
            "PS5 IP address, e.g. 192.168.1.50",
            &settings.host,
        );
        let link_input = input(
            window,
            cx,
            "Paste a direct download link (https://…) or a curl command",
            "",
        );
        let name_input = input(window, cx, "Filled in from the link", "");
        let relink_input = input(window, cx, "Paste a fresh link for the same file", "");
        let ftp_port_input = input(window, cx, "2121", &settings.ftp_port.to_string());
        let loader_port_input = input(window, cx, "9021", &settings.loader_port.to_string());
        let dir_input = input(window, cx, "/data/homebrew", &settings.download_dir);
        let conns = settings.connections;
        let conns_slider = cx.new(|_| {
            SliderState::new()
                .min(1.)
                .max(16.)
                .step(1.)
                .default_value(conns as f32)
        });

        let subscriptions = vec![
            // Follow the system's light/dark mode while running.
            cx.observe_window_appearance(window, |_, window, cx| {
                crate::theme::sync(window, cx);
                crate::app_icon::apply(crate::theme::is_dark(cx));
            }),
            cx.subscribe_in(
                &host_input,
                window,
                |this, _, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        this.connect(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &link_input,
                window,
                |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => {
                        this.add_error = None;
                        this.update_suggestion(window, cx);
                    }
                    InputEvent::PressEnter { .. } => this.add(window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &name_input,
                window,
                |this, input, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => {
                        let v = input.read(cx).value();
                        this.name_edited = !v.is_empty() && v != this.suggested_name;
                        this.add_error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.add(window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &dir_input,
                window,
                |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => {
                        this.add_error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.add(window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(&conns_slider, window, |this, _, ev: &SliderEvent, _, cx| {
                let (SliderEvent::Change(v) | SliderEvent::Release(v)) = ev;
                this.draft_conns = (v.end().round() as u8).clamp(1, 16);
                cx.notify();
            }),
            cx.subscribe_in(
                &relink_input,
                window,
                |this, _, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        this.send_relink(window, cx);
                    }
                },
            ),
        ];

        let mut app = Ps5dlApp {
            draft_conns: settings.connections,
            draft_insecure: settings.insecure,
            settings,
            host_input,
            link_input,
            name_input,
            relink_input,
            ftp_port_input,
            loader_port_input,
            dir_input,
            conns_slider,
            name_edited: false,
            suggested_name: SharedString::default(),
            conn: Conn::Idle,
            target: None,
            generation: 0,
            _poller: None,
            refresh_jobs: true,
            connected_at: None,
            status: None,
            jobs: Vec::new(),
            beat: None,
            beat_changed: None,
            busy: None,
            add_error: None,
            relink_job: None,
            log_text: None,
            pill_open: false,
            _subscriptions: subscriptions,
        };
        if !app.settings.host.is_empty() {
            app.connect(window, cx);
        } else {
            app.host_input.update(cx, |s, cx| s.focus(window, cx));
        }
        app
    }

    // ------------------------------------------------------------ state --

    fn runner(&self) -> Runner {
        if self
            .beat_changed
            .is_some_and(|t| t.elapsed() < BEAT_TIMEOUT)
        {
            Runner::Running
        } else if self.conn != Conn::Online
            || self
                .connected_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(4))
        {
            Runner::Unknown
        } else {
            Runner::NotRunning
        }
    }

    /// Running and not paused. Payload 2.1+ stays loaded while paused ("stopped").
    fn working(&self) -> bool {
        self.runner() == Runner::Running
            && !self.status.as_ref().is_some_and(|s| s.state == "stopped")
    }

    /// The status, only if it describes a live download right now.
    fn live_status(&self) -> Option<&Status> {
        self.status
            .as_ref()
            .filter(|s| self.runner() == Runner::Running && s.is_busy() && s.job.is_some())
    }

    fn update_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.link_input.read(cx).value().to_string();
        let suggestion = parse_link(&text)
            .ok()
            .and_then(|url| file_name_from_url(&url))
            .unwrap_or_default();
        if !self.name_edited {
            self.suggested_name = suggestion.clone().into();
            self.name_input
                .update(cx, |s, cx| s.set_value(suggestion, window, cx));
        }
        cx.notify();
    }

    /// (folder, full path on the PS5) from the folder and file name fields.
    fn out_path(&self, cx: &App) -> Result<(String, String), String> {
        let dir = self.dir_input.read(cx).value().trim().to_string();
        let name = self.name_input.read(cx).value().trim().to_string();
        if dir.is_empty() || !dir.starts_with('/') {
            return Err(
                "The folder must be a full path on the PS5 starting with /, like /data/homebrew"
                    .into(),
            );
        }
        if name.is_empty() {
            return Err("Enter a file name to save it as, like game.7z".into());
        }
        if name.contains('/') || name == "." || name == ".." {
            return Err("The file name can't contain / (put folders in the Folder field).".into());
        }
        let dir = match dir.trim_end_matches('/') {
            "" => "/".to_string(),
            d => d.to_string(),
        };
        let out = format!("{}/{}", dir.trim_end_matches('/'), name);
        Ok((dir, out))
    }

    fn notify_ok(&self, msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
        let color = crate::theme::palette(cx).ok;
        window.push_notification(toast(IconName::CircleCheck, color, msg.into()), cx);
    }

    /// A failed action: stays until dismissed.
    fn notify_err(&self, msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
        let color = crate::theme::palette(cx).bad;
        window.push_notification(
            toast(IconName::CircleX, color, msg.into()).autohide(false),
            cx,
        );
    }

    /// A small slip (empty clipboard, bad input): goes away by itself.
    fn notify_hint(&self, msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
        let color = crate::theme::palette(cx).warn;
        window.push_notification(toast(IconName::TriangleAlert, color, msg.into()), cx);
    }

    // ------------------------------------------------------- connection --

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host_input.read(cx).value().trim().to_string();
        if host.is_empty() {
            self.conn = Conn::Offline("Enter the PS5's IP address first.".into());
            self.host_input.update(cx, |s, cx| s.focus(window, cx));
            cx.notify();
            return;
        }
        self.settings.host = host.clone();
        self.settings.save();
        let target = Target {
            host,
            ftp_port: self.settings.ftp_port,
            loader_port: self.settings.loader_port,
        };
        self.target = Some(target.clone());
        self.conn = Conn::Connecting;
        self.status = None;
        self.jobs.clear();
        self.beat = None;
        self.beat_changed = None;
        self.connected_at = None;
        self.log_text = None;
        self.refresh_jobs = true;
        self.generation += 1;
        let generation = self.generation;
        cx.notify();

        self._poller = Some(cx.spawn(async move |this, cx| {
            let mut ps5: Option<Ps5> = None;
            let mut tick: u64 = 0;
            let mut prev_key = None;
            loop {
                let force = this
                    .update(cx, |this, _| std::mem::take(&mut this.refresh_jobs))
                    .unwrap_or(false);
                let full = force || tick.is_multiple_of(4);
                let t = target.clone();
                let (conn, result) = cx
                    .background_executor()
                    .spawn({
                        let prev_key = prev_key.clone();
                        async move { poll_once(ps5, t, full, prev_key) }
                    })
                    .await;
                ps5 = conn;
                let ok = result.is_ok();
                let keep_going = this
                    .update(cx, |this, cx| {
                        if this.generation != generation {
                            return false;
                        }
                        match result {
                            Ok(p) => {
                                prev_key = Some(p.key.clone());
                                this.apply_poll(p);
                            }
                            Err(e) => {
                                this.conn = Conn::Offline(e);
                                this.connected_at = None;
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
                tick += 1;
                cx.background_executor()
                    .timer(if ok { POLL } else { RETRY })
                    .await;
            }
        }));
    }

    fn apply_poll(&mut self, p: PollResult) {
        if self.conn != Conn::Online {
            self.conn = Conn::Online;
            self.connected_at = Some(Instant::now());
        }
        let beat = p.status.as_ref().and_then(|s| s.beat);
        if beat != self.beat {
            // The very first reading tells us nothing; a change does.
            if self.beat.is_some() {
                self.beat_changed = Some(Instant::now());
            }
            self.beat = beat;
        }
        self.status = p.status;
        if let Some(jobs) = p.jobs {
            self.jobs = jobs;
            if let Some(n) = self.relink_job {
                if !self.jobs.iter().any(|j| j.num == n && j.state.relinkable()) {
                    self.relink_job = None;
                }
            }
        }
    }

    // ---------------------------------------------------------- actions --

    /// Runs `work` on a fresh connection in the background, then `done` on the UI.
    fn run<T: Send + 'static>(
        &mut self,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&mut Ps5) -> ps5dl_core::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(target) = self.target.clone() else {
            self.notify_err("Connect to your PS5 first.", window, cx);
            return;
        };
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(label);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut ps5 = Ps5::connect(target)?;
                    work(&mut ps5)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = None;
                this.refresh_jobs = true;
                match result {
                    Ok(v) => done(this, v, window, cx),
                    Err(e) => this.notify_err(e.to_string(), window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let url = match parse_link(&self.link_input.read(cx).value()) {
            Ok(u) => u,
            Err(e) => {
                self.add_error = Some(e);
                cx.notify();
                return;
            }
        };
        let (dir, out) = match self.out_path(cx) {
            Ok(v) => v,
            Err(e) => {
                self.add_error = Some(e);
                cx.notify();
                return;
            }
        };
        let (conns, insecure) = (self.settings.connections, self.settings.insecure);
        let running = self.working();
        self.run(
            "add",
            window,
            cx,
            move |ps5| {
                let num = ps5.add(&url, &out, conns, insecure)?;
                let started = if running {
                    false
                } else {
                    ps5.ensure_running(PAYLOAD)?
                };
                Ok((num, out, started))
            },
            move |this, (num, out, started), window, cx| {
                let name = out.rsplit('/').next().unwrap_or(&out).to_string();
                // Remember the folder for next time.
                if this.settings.download_dir != dir {
                    this.settings.download_dir = dir;
                    this.settings.save();
                }
                this.name_edited = false;
                this.suggested_name = SharedString::default();
                this.link_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                this.name_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                let extra = if started {
                    " Started the downloader on the PS5."
                } else {
                    ""
                };
                this.notify_ok(format!("Added job {num:04}: {name}.{extra}"), window, cx);
            },
        );
    }

    fn paste_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        if text.trim().is_empty() {
            self.notify_hint(
                "The clipboard is empty. Copy the download link first.",
                window,
                cx,
            );
            return;
        }
        self.link_input
            .update(cx, |s, cx| s.set_value(text.trim().to_string(), window, cx));
        self.update_suggestion(window, cx);
    }

    fn paste_relink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        if text.trim().is_empty() {
            self.notify_hint(
                "The clipboard is empty. Copy the fresh link first.",
                window,
                cx,
            );
            return;
        }
        self.relink_input
            .update(cx, |s, cx| s.set_value(text.trim().to_string(), window, cx));
    }

    fn resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "resume",
            window,
            cx,
            |ps5| ps5.ensure_running(PAYLOAD),
            |this, sent, window, cx| {
                if sent {
                    this.notify_ok("Started the downloader on the PS5.", window, cx);
                } else {
                    this.notify_ok("Resumed.", window, cx);
                }
            },
        );
    }

    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "stop",
            window,
            cx,
            |ps5| ps5.stop(),
            |this, _, window, cx| {
                this.notify_ok(
                    "Pausing. Progress is kept; press Resume to continue.",
                    window,
                    cx,
                );
            },
        );
    }

    fn skip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "skip",
            window,
            cx,
            |ps5| ps5.skip(),
            |this, _, window, cx| {
                this.notify_ok(
                "Skipping the current game (progress kept). Give it a new link to come back to it.",
                window,
                cx,
            );
            },
        );
    }

    fn remove(&mut self, num: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "remove",
            window,
            cx,
            move |ps5| ps5.remove(num),
            move |this, _, window, cx| {
                if this.relink_job == Some(num) {
                    this.relink_job = None;
                }
                this.notify_ok(
                    format!("Removed job {num:04}. A partly downloaded file stays on the PS5."),
                    window,
                    cx,
                );
            },
        );
    }

    fn clear_finished(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "clear",
            window,
            cx,
            |ps5| ps5.clear_finished(),
            |this, n, window, cx| {
                this.notify_ok(
                    format!(
                        "Cleared {n} finished entr{}.",
                        if n == 1 { "y" } else { "ies" }
                    ),
                    window,
                    cx,
                );
            },
        );
    }

    fn confirm_clear_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let view = view.clone();
            alert
                .icon(Icon::new(IconName::TriangleAlert).text_color(cx.theme().warning))
                .title("Empty the whole queue?")
                .description(
                    "This stops the current download and removes every entry, queued ones too. \
                     Partly downloaded files stay on the PS5; adding a game again with the same \
                     save path resumes it.",
                )
                .ok_text("Empty queue")
                .ok_variant(ButtonVariant::Danger)
                .confirm()
                .on_ok(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.clear_all(window, cx));
                    true
                })
        });
    }

    fn clear_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "clear-all",
            window,
            cx,
            |ps5| ps5.clear_all(),
            |this, n, window, cx| {
                this.relink_job = None;
                this.notify_ok(format!("Emptied the queue ({n} removed)."), window, cx);
            },
        );
    }

    fn start_relink(&mut self, num: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.relink_job = Some(num);
        self.relink_input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// The job a fresh link goes to: the one picked, else the one paused on an expired link.
    fn relink_target(&self) -> Option<u32> {
        self.relink_job.or_else(|| {
            self.live_status()
                .filter(|s| s.state == "expired")
                .and_then(|s| s.job)
        })
    }

    fn send_relink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(num) = self.relink_target() else {
            return;
        };
        let url = match parse_link(&self.relink_input.read(cx).value()) {
            Ok(u) => u,
            Err(e) => {
                self.notify_hint(e, window, cx);
                return;
            }
        };
        let running = self.working();
        self.run(
            "relink",
            window,
            cx,
            move |ps5| {
                ps5.relink(num, &url)?;
                if !running {
                    ps5.ensure_running(PAYLOAD)?;
                }
                Ok(())
            },
            move |this, _, window, cx| {
                this.relink_job = None;
                this.relink_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                this.notify_ok(format!("Gave job {num:04} the new link."), window, cx);
            },
        );
    }

    fn load_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "log",
            window,
            cx,
            |ps5| ps5.log(),
            |this, text, _, cx| {
                this.log_text = Some(text);
                cx.notify();
            },
        );
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Start from the saved values; nothing changes until Save.
        let (ftp, loader) = (self.settings.ftp_port, self.settings.loader_port);
        self.ftp_port_input
            .update(cx, |s, cx| s.set_value(ftp.to_string(), window, cx));
        self.loader_port_input
            .update(cx, |s, cx| s.set_value(loader.to_string(), window, cx));
        self.draft_conns = self.settings.connections;
        self.draft_insecure = self.settings.insecure;
        let conns = self.draft_conns as f32;
        self.conns_slider
            .update(cx, |s, cx| s.set_value(conns, window, cx));
        let view = cx.entity();
        window.open_sheet_at(Placement::Right, cx, move |sheet, window, cx| {
            view.update(cx, |this, cx| this.settings_sheet(sheet, window, cx))
        });
    }

    fn open_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity();
        window.open_sheet_at(Placement::Right, cx, move |sheet, window, cx| {
            view.update(cx, |this, cx| this.log_sheet(sheet, window, cx))
        });
        self.load_log(window, cx);
    }

    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read =
            |e: &Entity<InputState>, cx: &Context<Self>| e.read(cx).value().trim().to_string();
        let ftp: Option<u16> = read(&self.ftp_port_input, cx)
            .parse()
            .ok()
            .filter(|p| *p > 0);
        let loader: Option<u16> = read(&self.loader_port_input, cx)
            .parse()
            .ok()
            .filter(|p| *p > 0);
        let conns = self.draft_conns.clamp(1, 16);
        let (Some(ftp), Some(loader)) = (ftp, loader) else {
            self.notify_hint("The ports must be numbers, like 2121 and 9021.", window, cx);
            return;
        };
        let reconnect = ftp != self.settings.ftp_port || loader != self.settings.loader_port;
        self.settings.ftp_port = ftp;
        self.settings.loader_port = loader;
        self.settings.connections = conns;
        self.settings.insecure = self.draft_insecure;
        self.settings.save();
        window.close_sheet(cx);
        self.notify_ok("Settings saved.", window, cx);
        if reconnect && self.target.is_some() {
            self.connect(window, cx);
        }
        cx.notify();
    }
}

// ------------------------------------------------------------ polling --

type PollKey = (String, Option<u32>, u32);

struct PollResult {
    status: Option<Status>,
    jobs: Option<Vec<Job>>,
    key: PollKey,
}

/// One round of polling (runs on a background thread). Keeps the connection
/// for the next round unless something went wrong.
fn poll_once(
    conn: Option<Ps5>,
    target: Target,
    full: bool,
    prev_key: Option<PollKey>,
) -> (Option<Ps5>, Result<PollResult, String>) {
    let mut ps5 = match conn {
        Some(p) => p,
        None => match Ps5::connect(target) {
            Ok(p) => p,
            Err(e) => return (None, Err(e.to_string())),
        },
    };
    let result = (|| {
        let status = ps5.status()?;
        let key: PollKey = status
            .as_ref()
            .map(|s| (s.state.clone(), s.job, s.pending))
            .unwrap_or_default();
        // Re-read the queue now and then, and whenever the payload moves on.
        let jobs = if full || prev_key.as_ref() != Some(&key) {
            Some(ps5.jobs()?)
        } else {
            None
        };
        Ok::<_, ps5dl_core::Error>(PollResult { status, jobs, key })
    })();
    match result {
        Ok(r) => (Some(ps5), Ok(r)),
        Err(e) => (None, Err(e.to_string())),
    }
}
