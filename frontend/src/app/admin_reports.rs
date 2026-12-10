//! Automatic voice diagnostic reports in the admin dashboard: the watch list,
//! classified reports, one report's detail and the server's recent voice
//! connections. Reports hold timings and measurements only; reasons, stages and
//! event names from the client are technical identifiers and shown verbatim.
use super::super::Ui;
use leptos::prelude::*;
use thiscord_shared::{ApiError, diagnostics::*, pagination::PageCursor};
use wasm_bindgen::JsCast;

const PAGE_SIZE: u16 = 25;
const LIST_TIMEOUT_MS: u32 = 4_000;
const DETAIL_TIMEOUT_MS: u32 = 10_000;
const REFRESH_MS: u32 = 30_000;
/// Server-side answers at least this slow are highlighted.
const SLOW_ANSWER_MS: u32 = 3_000;
const FOCUS: &str =
    "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-indigo-400";
const BUTTON: &str = "rounded-lg bg-slate-800 px-4 py-2 text-sm hover:bg-slate-700 disabled:opacity-50 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-indigo-400";
const PRIMARY: &str = "rounded-lg bg-indigo-600 px-4 py-2 text-sm font-medium text-white hover:bg-indigo-500 disabled:opacity-50 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-indigo-400";
const TABLE: &str = "w-full whitespace-nowrap text-left text-xs";
const TH: &str = "px-3 py-2 font-medium";
const TD: &str = "px-3 py-2 font-mono";
const TD_BAD: &str = "px-3 py-2 font-mono bg-amber-950/40 text-amber-200";
const DASH: &str = "—";

enum Failure {
    /// 404: an older server without these routes, or a removed report.
    NotFound,
    Text(String),
}

async fn call<T: serde::de::DeserializeOwned>(
    token: &str,
    path: &str,
    body: Option<&WatchUpdate>,
    timeout_ms: u32,
) -> Result<T, Failure> {
    let url = format!("{}{path}", crate::account_client::api_base());
    let authorization = format!("Bearer {token}");
    let fetch = async {
        let builder = if body.is_some() {
            gloo_net::http::Request::post(&url)
        } else {
            gloo_net::http::Request::get(&url)
        }
        .header("Authorization", &authorization);
        let sent = match body {
            Some(body) => match builder.json(body) {
                Ok(request) => request.send().await,
                Err(error) => Err(error),
            },
            None => builder.send().await,
        };
        let response =
            sent.map_err(|_| Failure::Text(crate::i18n::t("Cannot reach the server.").to_owned()))?;
        let status = response.status();
        if status == 404 {
            return Err(Failure::NotFound);
        }
        if !response.ok() {
            let detail = response
                .json::<ApiError>()
                .await
                .map(|e| crate::i18n::api_error(&e))
                .unwrap_or_else(|_| {
                    thiscord_frontend::localized_format!(
                        crate::i18n::language(),
                        "Server returned HTTP {status}",
                        status = status
                    )
                });
            return Err(Failure::Text(detail));
        }
        response.json::<T>().await.map_err(|_| {
            Failure::Text(crate::i18n::t("Server returned an invalid response").to_owned())
        })
    };
    match futures_util::future::select(
        Box::pin(fetch),
        Box::pin(gloo_timers::future::TimeoutFuture::new(timeout_ms)),
    )
    .await
    {
        futures_util::future::Either::Left((result, _)) => result,
        futures_util::future::Either::Right(_) => Err(Failure::Text(
            crate::i18n::t("The server did not respond in time.").to_owned(),
        )),
    }
}

/// Ignore responses after logout or unmount; never show an old session's data.
fn stale(ui: Ui, token: &str, owner: impl IsDisposed) -> bool {
    owner.is_disposed() || ui.token.try_get_untracked().flatten().as_deref() != Some(token)
}

/// Every refresh of the section: manual ones also reload the watch list.
#[derive(Clone, Copy, PartialEq)]
struct Pulse {
    count: u64,
    manual: bool,
}

#[component]
pub(super) fn VoiceReports(ui: Ui) -> impl IntoView {
    let unsupported = RwSignal::new(false);
    let pulse = RwSignal::new(Pulse {
        count: 0,
        manual: true,
    });
    let selected = RwSignal::new(None::<DiagnosticReportId>);
    let (abort, registration) = futures_util::future::AbortHandle::new_pair();
    on_cleanup(move || abort.abort());
    leptos::task::spawn_local(async move {
        let _ = futures_util::future::Abortable::new(
            async move {
                loop {
                    gloo_timers::future::TimeoutFuture::new(REFRESH_MS).await;
                    if pulse.is_disposed() {
                        return;
                    }
                    if !unsupported.get_untracked() {
                        pulse.update(|p| {
                            *p = Pulse {
                                count: p.count + 1,
                                manual: false,
                            }
                        });
                    }
                }
            },
            registration,
        )
        .await;
    });
    let refresh = move |_| {
        unsupported.set(false);
        pulse.update(|p| {
            *p = Pulse {
                count: p.count + 1,
                manual: true,
            }
        });
    };
    view! {
        <section class="space-y-8 rounded-xl border border-slate-800 bg-slate-900/60 p-5" aria-labelledby="voice-reports-title">
            <div class="space-y-3">
                <div class="flex flex-wrap items-center justify-between gap-3">
                    <h2 id="voice-reports-title" class="text-xl font-semibold">{move || crate::i18n::t("Voice reports")}</h2>
                    <button type="button" class=BUTTON on:click=refresh>{move || crate::i18n::t("Refresh")}</button>
                </div>
                <p class="max-w-4xl text-sm leading-relaxed text-slate-400">{move || crate::i18n::t("Watched people's desktop apps automatically report their next voice joins: every join attempt and the first minutes of the call, with a background network and computer check. Reports contain timings and measurements only, never audio, messages or addresses. The person is not notified and does not need to do anything. Requires a desktop app version that supports reports.")}</p>
            </div>
            <Show
                when=move || !unsupported.get()
                fallback=move || view! {<p class="text-sm text-slate-400" role="status">{move || crate::i18n::t("This server does not support voice reports yet.")}</p>}
            >
                <WatchEditor ui=ui unsupported=unsupported pulse=pulse/>
                <ReportList ui=ui unsupported=unsupported pulse=pulse selected=selected/>
                <RecentConnections ui=ui unsupported=unsupported pulse=pulse/>
            </Show>
            <For
                each=move || { selected.get().into_iter().collect::<Vec<_>>() }
                key=|id| *id
                children=move |id| view! {<ReportDialog ui=ui id=id close=Callback::new(move |_| selected.set(None))/>}
            />
        </section>
    }
}

// ---------------------------------------------------------------- watch list

/// Usernames separated by lines, spaces, commas or semicolons, without repeats.
fn usernames(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in text
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|name| !name.is_empty())
    {
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
}

#[component]
fn WatchEditor(ui: Ui, unsupported: RwSignal<bool>, pulse: RwSignal<Pulse>) -> impl IntoView {
    let list = RwSignal::new(None::<WatchList>);
    let text = RwSignal::new(String::new());
    let edited = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let writing = RwSignal::new(false);
    let saved = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let send = move |body: Option<WatchUpdate>| {
        if busy.get_untracked() {
            return;
        }
        let Some(token) = ui.token.get_untracked() else {
            return;
        };
        busy.set(true);
        let saving = body.is_some();
        writing.set(saving);
        leptos::task::spawn_local(async move {
            let result =
                call::<WatchList>(&token, ADMIN_WATCH_PATH, body.as_ref(), LIST_TIMEOUT_MS).await;
            if stale(ui, &token, busy) {
                return;
            }
            busy.set(false);
            match result {
                Ok(value) => {
                    error.set(String::new());
                    // Never overwrite names the owner is still typing.
                    if saving || !edited.get_untracked() {
                        text.set(
                            value
                                .entries
                                .iter()
                                .map(|entry| entry.username.as_str())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        );
                        edited.set(false);
                    }
                    saved.set(saving);
                    list.set(Some(value));
                }
                Err(Failure::NotFound) => unsupported.set(true),
                Err(Failure::Text(message)) => error.set(message),
            }
        });
    };
    Effect::new(move |previous: Option<()>| {
        let pulse = pulse.get();
        if previous.is_none() || pulse.manual {
            send(None);
        }
    });
    let too_many = move || text.with(|text| usernames(text).len() > MAX_WATCHED);
    view! {
        <div class="space-y-3" role="group" aria-labelledby="voice-watch-title">
            <h3 id="voice-watch-title" class="text-lg font-semibold">{move || crate::i18n::t("Watch list")}</h3>
            <label class="block max-w-2xl text-sm text-slate-400" for="voice-watch-names">{move || crate::i18n::t("Usernames to watch, one per line (spaces or commas also work). Save an empty list to stop all reports.")}</label>
            <textarea
                id="voice-watch-names"
                rows="4"
                spellcheck="false"
                autocomplete="off"
                class="block w-full max-w-xl rounded-lg border border-slate-700 bg-slate-900 px-4 py-2 font-mono text-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-indigo-400"
                prop:value=move || text.get()
                on:input=move |event| {
                    text.set(event_target_value(&event));
                    edited.set(true);
                    saved.set(false);
                }
            />
            <div class="flex flex-wrap items-center gap-3">
                <button
                    type="button"
                    class=PRIMARY
                    disabled=move || busy.get() || too_many()
                    on:click=move |_| send(Some(WatchUpdate { usernames: usernames(&text.get_untracked()) }))
                >
                    {move || if busy.get() && writing.get() { crate::i18n::t("Saving…") } else { crate::i18n::t("Save watch list") }}
                </button>
                <span role="status" class="text-sm text-emerald-300">{move || saved.get().then(|| crate::i18n::t("Watch list saved."))}</span>
            </div>
            <Show when=too_many>
                <p class="text-sm text-amber-300">{move || thiscord_frontend::localized_format!(crate::i18n::language(), "You can watch at most {} people.", MAX_WATCHED)}</p>
            </Show>
            <p class="text-sm text-amber-300" role="alert">{move || error.get()}</p>
            {move || list.get().map(|list| {
                let unknown = (!list.unknown.is_empty()).then(|| view! {
                    <p class="text-sm text-amber-300">{thiscord_frontend::localized_format!(crate::i18n::language(), "No account matches: {}", list.unknown.join(", "))}</p>
                });
                view! {{unknown}{watch_table(&list.entries)}}
            })}
        </div>
    }
}

fn watch_table(entries: &[Watched]) -> AnyView {
    if entries.is_empty() {
        return view! {<p class="text-sm text-slate-400">{crate::i18n::t("Nobody is watched. Reports are off.")}</p>}.into_any();
    }
    let rows = entries
        .iter()
        .map(|entry| {
            view! {
                <tr class="border-t border-slate-800">
                    <td class="px-3 py-2"><span class="font-medium">{entry.display_name.clone()}</span><span class="ml-2 text-slate-500">{format!("@{}", entry.username)}</span></td>
                    <td class="px-3 py-2">{crate::i18n::datetime(entry.since)}</td>
                    <td class=TD>{entry.reports}</td>
                    <td class="px-3 py-2">{entry.last_report_at.map(crate::i18n::datetime).unwrap_or_else(|| DASH.into())}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <div class="max-w-3xl overflow-x-auto rounded-lg border border-slate-800">
            <table class=TABLE>
                {head([crate::i18n::t("Person"), crate::i18n::t("Watching since"), crate::i18n::t("Reports received"), crate::i18n::t("Last report")])}
                <tbody>{rows}</tbody>
            </table>
        </div>
    }
    .into_any()
}

// ------------------------------------------------------------------- reports

#[derive(Clone, Copy, PartialEq)]
enum Load {
    /// The first page of the current tab, replacing what is shown.
    Replace,
    /// The next older page, appended.
    Older,
    /// Counts always; the first page only while no older page is shown.
    Background,
}

#[derive(Clone, Copy)]
struct List {
    ui: Ui,
    unsupported: RwSignal<bool>,
    /// `None` until the first counts choose the default tab.
    tab: RwSignal<Option<Severity>>,
    counts: RwSignal<Option<Counts>>,
    items: RwSignal<Vec<ReportSummary>>,
    cursor: RwSignal<Option<PageCursor>>,
    older: RwSignal<bool>,
    loading: RwSignal<bool>,
    error: RwSignal<String>,
    /// Responses of an earlier tab or reload are ignored.
    generation: RwSignal<u64>,
}

fn default_tab(counts: Counts) -> Severity {
    if counts.critical > 0 {
        Severity::Critical
    } else if counts.degraded > 0 {
        Severity::Degraded
    } else {
        Severity::Clean
    }
}

impl List {
    fn load(self, load: Load) {
        let Some(token) = self.ui.token.get_untracked() else {
            return;
        };
        if load != Load::Replace && self.loading.get_untracked() {
            return;
        }
        let after = match (load, self.cursor.get_untracked()) {
            (Load::Older, None) => return,
            (Load::Older, Some(cursor)) => Some(String::from(cursor)),
            _ => None,
        };
        if load == Load::Replace {
            self.generation.update(|generation| *generation += 1);
        }
        let generation = self.generation.get_untracked();
        let severity = self.tab.get_untracked();
        let mut path = format!(
            "{ADMIN_REPORTS_PATH}?severity={}&limit={PAGE_SIZE}",
            severity.unwrap_or(Severity::Critical).code()
        );
        if let Some(after) = after {
            path.push_str("&after=");
            path.push_str(&String::from(js_sys::encode_uri_component(&after)));
        }
        self.loading.set(true);
        leptos::task::spawn_local(async move {
            let result = call::<ReportPage>(&token, &path, None, LIST_TIMEOUT_MS).await;
            if stale(self.ui, &token, self.loading) || self.generation.get_untracked() != generation
            {
                return;
            }
            self.loading.set(false);
            let page = match result {
                Ok(page) => page,
                Err(Failure::NotFound) => return self.unsupported.set(true),
                Err(Failure::Text(message)) => return self.error.set(message),
            };
            self.error.set(String::new());
            if self.counts.get_untracked() != Some(page.counts) {
                self.counts.set(Some(page.counts));
            }
            if severity.is_none() {
                let chosen = default_tab(page.counts);
                self.tab.set(Some(chosen));
                if chosen != Severity::Critical {
                    return self.load(Load::Replace);
                }
            }
            match load {
                Load::Older => {
                    self.items.update(|items| items.extend(page.items));
                    self.cursor.set(page.next_cursor);
                    self.older.set(true);
                }
                Load::Background if self.older.get_untracked() => {}
                _ => {
                    if self.items.with_untracked(|items| *items != page.items) {
                        self.items.set(page.items);
                    }
                    if self
                        .cursor
                        .with_untracked(|cursor| *cursor != page.next_cursor)
                    {
                        self.cursor.set(page.next_cursor);
                    }
                    self.older.set(false);
                }
            }
        });
    }

    fn select(self, severity: Severity) {
        if self.tab.get_untracked() == Some(severity) {
            return;
        }
        self.tab.set(Some(severity));
        self.items.set(Vec::new());
        self.cursor.set(None);
        self.older.set(false);
        self.error.set(String::new());
        self.load(Load::Replace);
    }
}

fn tab_label(severity: Severity, counts: Option<Counts>) -> String {
    let count = counts
        .map(|counts| counts.of(severity).to_string())
        .unwrap_or_else(|| "…".into());
    let language = crate::i18n::language();
    match severity {
        Severity::Critical => {
            thiscord_frontend::localized_format!(language, "Critical — check now ({})", count)
        }
        Severity::Degraded => {
            thiscord_frontend::localized_format!(language, "Bad service — check soon ({})", count)
        }
        Severity::Clean => {
            thiscord_frontend::localized_format!(language, "Clean — info ({})", count)
        }
    }
}

fn empty_tab(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => crate::i18n::t("Nothing needs immediate attention."),
        Severity::Degraded => crate::i18n::t("No reports of bad service."),
        Severity::Clean => crate::i18n::t("No clean reports."),
    }
}

#[component]
fn ReportList(
    ui: Ui,
    unsupported: RwSignal<bool>,
    pulse: RwSignal<Pulse>,
    selected: RwSignal<Option<DiagnosticReportId>>,
) -> impl IntoView {
    let list = List {
        ui,
        unsupported,
        tab: RwSignal::new(None),
        counts: RwSignal::new(None),
        items: RwSignal::new(Vec::new()),
        cursor: RwSignal::new(None),
        older: RwSignal::new(false),
        loading: RwSignal::new(false),
        error: RwSignal::new(String::new()),
        generation: RwSignal::new(0),
    };
    Effect::new(move |previous: Option<()>| {
        let pulse = pulse.get();
        list.load(if previous.is_none() || pulse.manual {
            Load::Replace
        } else {
            Load::Background
        });
    });
    let keys = move |event: web_sys::KeyboardEvent| {
        let all = Severity::ALL;
        let current = list
            .tab
            .get_untracked()
            .and_then(|tab| all.iter().position(|s| *s == tab))
            .unwrap_or(0);
        let next = match event.key().as_str() {
            "ArrowRight" => (current + 1) % all.len(),
            "ArrowLeft" => (current + all.len() - 1) % all.len(),
            "Home" => 0,
            "End" => all.len() - 1,
            _ => return,
        };
        event.prevent_default();
        list.select(all[next]);
        if let Some(tab) = document()
            .get_element_by_id(&format!("voice-tab-{}", all[next].code()))
            .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = tab.focus();
        }
    };
    let tabs = Severity::ALL
        .into_iter()
        .map(|severity| {
            let chosen = move || list.tab.get() == Some(severity);
            let tone = match severity {
                Severity::Critical => "border-rose-400 text-rose-200",
                Severity::Degraded => "border-amber-400 text-amber-200",
                Severity::Clean => "border-slate-300 text-slate-100",
            };
            view! {
                <button
                    type="button"
                    role="tab"
                    id=format!("voice-tab-{}", severity.code())
                    aria-controls="voice-tab-panel"
                    aria-selected=move || if chosen() { "true" } else { "false" }
                    tabindex=move || if chosen() { "0" } else { "-1" }
                    class=move || format!(
                        "-mb-px border-b-2 px-3 py-2 text-sm {FOCUS} {}",
                        if chosen() { tone } else { "border-transparent text-slate-400 hover:text-slate-200" }
                    )
                    on:click=move |_| list.select(severity)
                >
                    {move || tab_label(severity, list.counts.get())}
                </button>
            }
        })
        .collect_view();
    view! {
        <div class="space-y-4">
            <h3 class="text-lg font-semibold">{move || crate::i18n::t("Received reports")}</h3>
            <div role="tablist" aria-label=move || crate::i18n::t("Reports by severity") class="flex flex-wrap gap-x-2 border-b border-slate-800" on:keydown=keys>
                {tabs}
            </div>
            <div
                id="voice-tab-panel"
                role="tabpanel"
                tabindex="0"
                aria-labelledby=move || format!("voice-tab-{}", list.tab.get().unwrap_or(Severity::Critical).code())
                class=format!("space-y-3 rounded-lg {FOCUS}")
            >
                <p class="text-sm text-amber-300" role="alert">{move || list.error.get()}</p>
                {move || {
                    let items = list.items.get();
                    if !items.is_empty() {
                        view! {<ul class="space-y-3">{items.into_iter().map(|report| report_card(report, selected)).collect_view()}</ul>}.into_any()
                    } else if list.loading.get() {
                        view! {<p class="text-sm text-slate-400" role="status">{crate::i18n::t("Loading reports…")}</p>}.into_any()
                    } else if let (Some(tab), Some(_)) = (list.tab.get(), list.counts.get()) {
                        view! {
                            <div class="rounded-xl border border-dashed border-slate-700 p-10 text-center">
                                <p class="font-medium">{empty_tab(tab)}</p>
                                <p class="mt-2 text-sm text-slate-400">{crate::i18n::t("Reports appear here after a watched person joins voice with a desktop app that supports them.")}</p>
                            </div>
                        }.into_any()
                    } else {
                        ().into_any()
                    }
                }}
                <Show when=move || list.cursor.with(Option::is_some) && !list.items.with(Vec::is_empty)>
                    <button type="button" class=BUTTON disabled=move || list.loading.get() on:click=move |_| list.load(Load::Older)>
                        {move || if list.loading.get() { crate::i18n::t("Loading…") } else { crate::i18n::t("Load older") }}
                    </button>
                </Show>
            </div>
        </div>
    }
}

fn severity_label(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => crate::i18n::t("Critical"),
        Severity::Degraded => crate::i18n::t("Bad service"),
        Severity::Clean => crate::i18n::t("Clean"),
    }
}

fn severity_tone(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "border-rose-800 bg-rose-950/60 text-rose-200",
        Severity::Degraded => "border-amber-800 bg-amber-950/60 text-amber-200",
        Severity::Clean => "border-slate-700 bg-slate-800/60 text-slate-300",
    }
}

fn code_label(code: Code) -> &'static str {
    match code {
        Code::NeverConnected => crate::i18n::t("Never connected"),
        Code::RepeatedJoinFailures => crate::i18n::t("Repeated join failures"),
        Code::JoinFailed => crate::i18n::t("A join attempt failed"),
        Code::RepeatedDrops => crate::i18n::t("Call dropped repeatedly"),
        Code::CallDropped => crate::i18n::t("Call dropped"),
        Code::VerySlowJoin => crate::i18n::t("Very slow join"),
        Code::SlowJoin => crate::i18n::t("Slow join"),
        Code::SlowGathering => crate::i18n::t("Slow network route discovery"),
        Code::SlowSignaling => crate::i18n::t("Slow signaling"),
        Code::HighPing => crate::i18n::t("High ping"),
        Code::PingSpikes => crate::i18n::t("Ping spikes"),
        Code::HighJitter => crate::i18n::t("High jitter"),
        Code::PacketLoss => crate::i18n::t("Packet loss"),
        Code::IceRestarts => crate::i18n::t("Media path restarted"),
        Code::SignalingRecoveries => crate::i18n::t("Control connection recovered"),
        Code::NetworkChanged => crate::i18n::t("Network changed"),
        Code::LocalNetwork => crate::i18n::t("Home network problem"),
        Code::InternetPath => crate::i18n::t("Internet line problem"),
        Code::UdpDelayed => crate::i18n::t("UDP delayed"),
        Code::PathUnstable => crate::i18n::t("Unstable path to the server"),
        Code::NewFlowsDelayed => crate::i18n::t("New connections delayed"),
        Code::AppStarved => crate::i18n::t("App ran late"),
        Code::HighCpu => crate::i18n::t("High CPU use"),
        Code::HighMemory => crate::i18n::t("High memory use"),
        Code::Incomplete => crate::i18n::t("Report incomplete"),
        Code::Unknown => crate::i18n::t("Other finding"),
    }
}

fn code_hint(code: Code) -> &'static str {
    match code {
        Code::NeverConnected => crate::i18n::t(
            "Every join attempt failed, so this person had no voice at all. The attempts table shows the step where each attempt stopped.",
        ),
        Code::RepeatedJoinFailures => crate::i18n::t(
            "Two or more attempts failed before voice finally connected. Compare the reason and stage of the failed attempts.",
        ),
        Code::JoinFailed => crate::i18n::t(
            "One attempt failed and the automatic retry worked. Worth a look if it keeps happening.",
        ),
        Code::RepeatedDrops => crate::i18n::t(
            "Voice connected but was lost more than once. Look for loss or delay in the network probe around the drops.",
        ),
        Code::CallDropped => crate::i18n::t(
            "Voice connected and was lost once. The detail shows how long it held and why it ended.",
        ),
        Code::VerySlowJoin => crate::i18n::t(
            "It took 20 seconds or more until voice worked. The attempts table shows which step was slow.",
        ),
        Code::SlowJoin => crate::i18n::t(
            "It took 5 seconds or more until voice worked. The attempts table shows which step was slow.",
        ),
        Code::SlowGathering => crate::i18n::t(
            "Finding this computer's network routes took 3 seconds or more: the STUN/TURN lookups were slow or their first packets were lost. Compare the STUN columns of the network probe.",
        ),
        Code::SlowSignaling => crate::i18n::t(
            "Reaching the server's voice signaling took 3 seconds or more. Usually the internet line or the server itself was slow.",
        ),
        Code::HighPing => crate::i18n::t(
            "The round trip to the voice server was high for most of the call, so speech may have felt delayed.",
        ),
        Code::PingSpikes => crate::i18n::t(
            "Ping was usually fine but jumped high at times, which causes short stutters.",
        ),
        Code::HighJitter => crate::i18n::t(
            "Packets arrived unevenly, which makes voice choppy. Often caused by Wi-Fi or a busy connection.",
        ),
        Code::PacketLoss => crate::i18n::t(
            "Some of this person's voice packets never reached the server, so parts of their speech may be missing.",
        ),
        Code::IceRestarts => crate::i18n::t(
            "The media path was lost and had to be negotiated again. Check the network probe at the same time.",
        ),
        Code::SignalingRecoveries => crate::i18n::t(
            "The control connection to the server dropped and was resumed. Voice may have paused meanwhile.",
        ),
        Code::NetworkChanged => crate::i18n::t(
            "The computer's network changed during the report, for example from Wi-Fi to cable. Information only.",
        ),
        Code::LocalNetwork => crate::i18n::t(
            "The first hop, the home router or Wi-Fi, was itself lossy or slow. Check the Wi-Fi signal, cables or the router.",
        ),
        Code::InternetPath => crate::i18n::t(
            "The home router was fine but the path to the server was lossy or slow: the internet line or the provider.",
        ),
        Code::UdpDelayed => crate::i18n::t(
            "System pings were fine but the app's own UDP probes were delayed or lost. Something is holding back UDP, such as a VPN, firewall or security software.",
        ),
        Code::PathUnstable => crate::i18n::t(
            "Probes to the server were delayed or lost, but the hop before it has no healthy measurement to tell where: this device has no system ping, or the router or server does not answer it. Compare with the call quality and the computer probe.",
        ),
        Code::NewFlowsDelayed => crate::i18n::t(
            "The established connection was fine but the first packets of new connections were lost. Typical of a firewall, security software or the router's connection tracking.",
        ),
        Code::AppStarved => crate::i18n::t(
            "The app's timers woke up far too late: the computer was too busy to run the app on time. Check CPU use and running games.",
        ),
        Code::HighCpu => crate::i18n::t(
            "The processor was nearly fully used for a while, which can make voice stutter.",
        ),
        Code::HighMemory => {
            crate::i18n::t("Memory was almost full, so the computer may have slowed down.")
        }
        Code::Incomplete => crate::i18n::t(
            "Some events did not fit in the report, so the timeline is shortened. Information only.",
        ),
        Code::Unknown => crate::i18n::t(
            "A finding from a newer server version that this page does not know yet.",
        ),
    }
}

fn outcome_label(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Connected => crate::i18n::t("Connected"),
        Outcome::Left => crate::i18n::t("Left the call"),
        Outcome::Dropped => crate::i18n::t("Dropped"),
        Outcome::Failed => crate::i18n::t("Failed"),
        Outcome::Abandoned => crate::i18n::t("Cancelled"),
        Outcome::Unfinished => crate::i18n::t("Still trying"),
    }
}

fn end_label(end: End) -> &'static str {
    match end {
        End::Observed => crate::i18n::t("Stayed connected for the whole observation"),
        End::Ended => crate::i18n::t("Ended early: the person left or the app gave up"),
        End::Capped => crate::i18n::t("Still retrying when the time limit was reached"),
    }
}

fn chip(finding: &Finding) -> impl IntoView + use<> {
    let detail = (!finding.detail.is_empty())
        .then(|| view! {<span class="font-mono opacity-80">{finding.detail.clone()}</span>});
    view! {
        <span class=format!("inline-flex flex-wrap items-center gap-x-1.5 rounded-full border px-2.5 py-0.5 text-xs {}", severity_tone(finding.severity))>
            <span class="font-medium">{code_label(finding.code)}</span>{detail}
        </span>
    }
}

fn report_card(
    report: ReportSummary,
    selected: RwSignal<Option<DiagnosticReportId>>,
) -> impl IntoView {
    let id = report.id;
    let accent = match report.assessment.severity {
        Severity::Critical => "border-rose-900",
        Severity::Degraded => "border-amber-900",
        Severity::Clean => "border-slate-800",
    };
    let voice = report.time_to_voice_ms.map_or_else(
        || crate::i18n::t("Never connected").to_owned(),
        |ms| {
            thiscord_frontend::localized_format!(
                crate::i18n::language(),
                "Voice after {}",
                seconds(f64::from(ms))
            )
        },
    );
    let activity = (!report.activity.is_empty()).then(|| {
        view! {<span>{thiscord_frontend::localized_format!(crate::i18n::language(), "Detected: {}", report.activity.join(", "))}</span>}
    });
    let findings = if report.assessment.findings.is_empty() {
        view! {<span class="text-xs text-slate-400">{crate::i18n::t("No problems found.")}</span>}
            .into_any()
    } else {
        report
            .assessment
            .findings
            .iter()
            .map(chip)
            .collect_view()
            .into_any()
    };
    view! {
        <li>
            <button
                type="button"
                class=format!("block w-full rounded-xl border bg-slate-950/40 p-4 text-left hover:bg-slate-800/60 {FOCUS} {accent}")
                aria-haspopup="dialog"
                on:click=move |_| selected.set(Some(id))
            >
                <span class="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
                    <span><span class="font-semibold">{report.display_name.clone()}</span><span class="ml-2 text-sm text-slate-400">{format!("@{}", report.username)}</span></span>
                    <span class="text-sm text-slate-400">{crate::i18n::datetime(report.started_at)}</span>
                </span>
                <span class="mt-2 flex flex-wrap gap-x-4 gap-y-1 text-xs text-slate-400">
                    <span class="font-mono">{format!("v{} · {}", report.client_version, report.platform)}</span>
                    <span>{thiscord_frontend::localized_format!(crate::i18n::language(), "Attempts: {}", report.attempts)}</span>
                    <span>{voice}</span>
                    {activity}
                </span>
                <span class="mt-3 flex flex-wrap gap-2">{findings}</span>
            </button>
        </li>
    }
}

// ------------------------------------------------------------------ formatting

fn num(value: f64, decimals: u8) -> String {
    crate::i18n::number(value, decimals)
}
fn opt_num(value: Option<f64>, decimals: u8) -> String {
    value.map_or_else(|| DASH.into(), |value| num(value, decimals))
}
fn opt_ms(value: Option<u32>) -> String {
    opt_num(value.map(f64::from), 0)
}
/// Milliseconds as "12.3 s".
fn seconds(ms: f64) -> String {
    thiscord_frontend::localized_format!(crate::i18n::language(), "{} s", num(ms / 1000.0, 1))
}
/// A report offset in seconds with an explicit sign.
fn offset(at_ms: i64) -> String {
    let value = num(at_ms as f64 / 1000.0, 1);
    if at_ms >= 0 {
        format!("+{value}")
    } else {
        value
    }
}
fn spread(value: Option<Spread>, decimals: u8, unit: &str) -> String {
    value.map_or_else(
        || DASH.into(),
        |s| {
            format!(
                "{} / {} {unit}",
                num(s.median, decimals),
                num(s.max, decimals)
            )
        },
    )
}

fn head<const N: usize>(labels: [&str; N]) -> impl IntoView + use<N> {
    let cells = labels
        .map(|label| view! {<th scope="col" class=TH>{label.to_owned()}</th>})
        .into_iter()
        .collect_view();
    view! {<thead class="text-slate-400"><tr>{cells}</tr></thead>}
}

fn fact(label: &str, value: String) -> impl IntoView + use<> {
    let label = label.to_owned();
    view! {<div><dt class="text-xs text-slate-400">{label}</dt><dd class="mt-1 font-mono text-sm">{value}</dd></div>}
}

fn section(title: &str, body: impl IntoView) -> impl IntoView {
    let title = title.to_owned();
    view! {<section class="mt-6 space-y-3"><h3 class="text-lg font-semibold">{title}</h3>{body}</section>}
}

fn note(text: &str) -> impl IntoView + use<> {
    let text = text.to_owned();
    view! {<p class="text-sm text-slate-400">{text}</p>}
}

// -------------------------------------------------------------------- detail

#[component]
fn ReportDialog(ui: Ui, id: DiagnosticReportId, close: Callback<()>) -> impl IntoView {
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    Effect::new(move |_| {
        if let Some(dialog) = dialog.get() {
            super::super::dialog::open(&dialog);
        }
    });
    let state = RwSignal::new(None::<Result<ReportDetail, String>>);
    if let Some(token) = ui.token.get_untracked() {
        leptos::task::spawn_local(async move {
            let path = format!("{ADMIN_REPORTS_PATH}/{id}");
            let result = call::<ReportDetail>(&token, &path, None, DETAIL_TIMEOUT_MS).await;
            if stale(ui, &token, state) {
                return;
            }
            state.set(Some(result.map_err(|failure| {
                match failure {
                    Failure::NotFound => {
                        crate::i18n::t("This report was not found. It may have been deleted.")
                            .to_owned()
                    }
                    Failure::Text(message) => message,
                }
            })));
        });
    }
    view! {
        <dialog node_ref=dialog aria-labelledby="voice-report-title" on:cancel=move |_: web_sys::Event| close.run(()) class="fixed inset-0 m-auto max-h-[90vh] w-full max-w-6xl overflow-auto rounded-xl border border-slate-700 bg-slate-950 p-6 text-slate-100 backdrop:bg-black/70">
            <header class="mb-5 flex items-start justify-between gap-4">
                <h2 id="voice-report-title" class="text-xl font-semibold">{move || state.with(|state| match state {
                    Some(Ok(detail)) => thiscord_frontend::localized_format!(crate::i18n::language(), "Voice report · {}", detail.summary.display_name),
                    _ => crate::i18n::t("Voice report").to_owned(),
                })}</h2>
                <button type="button" autofocus class=BUTTON on:click=move |_| close.run(())>{move || crate::i18n::t("Close")}</button>
            </header>
            {move || match state.get() {
                None => view! {<p class="text-slate-400" role="status">{crate::i18n::t("Loading report…")}</p>}.into_any(),
                Some(Err(message)) => view! {<p class="text-amber-300" role="alert">{message}</p>}.into_any(),
                Some(Ok(detail)) => report_body(detail).into_any(),
            }}
        </dialog>
    }
}

fn report_body(detail: ReportDetail) -> impl IntoView {
    let ReportDetail {
        summary,
        overview,
        report,
        server,
    } = detail;
    let severity = summary.assessment.severity;
    view! {
        <dl class="grid gap-4 rounded-xl border border-slate-800 bg-slate-900/60 p-4 sm:grid-cols-2 lg:grid-cols-3">
            {fact(crate::i18n::t("Person"), format!("{} · @{}", summary.display_name, summary.username))}
            {fact(crate::i18n::t("Started"), crate::i18n::datetime(report.started_at))}
            {fact(crate::i18n::t("Client"), format!("v{} · {}", report.client_version, report.platform))}
            {fact(crate::i18n::t("Recorded"), seconds(f64::from(report.duration_ms)))}
            {fact(crate::i18n::t("How it ended"), end_label(report.end).to_owned())}
            <div>
                <dt class="text-xs text-slate-400">{crate::i18n::t("Overall")}</dt>
                <dd class="mt-1"><span class=format!("inline-block rounded-full border px-2.5 py-0.5 text-xs font-medium {}", severity_tone(severity))>{severity_label(severity)}</span></dd>
            </div>
        </dl>
        {section(crate::i18n::t("Findings"), findings(&summary.assessment.findings))}
        {section(crate::i18n::t("Join attempts"), attempts_table(&overview.attempts))}
        {section(crate::i18n::t("Call quality"), quality(&overview))}
        {section(crate::i18n::t("Network probe"), network(&report.network, &overview))}
        {section(crate::i18n::t("Computer probe"), machine(&report.machine))}
        {section(crate::i18n::t("Activity and environment"), environment(&report.activity, &report.environment))}
        {section(crate::i18n::t("Server view"), view! {
            {note(crate::i18n::t("The server's record of this person's voice connections during the report."))}
            {if server.is_empty() {
                note(crate::i18n::t("The server has no matching connections. It may have restarted since.")).into_any()
            } else {
                connections_table(&server).into_any()
            }}
        })}
        <div class="mt-6">{timeline(&report.events, report.dropped_events)}</div>
    }
}

fn findings(findings: &[Finding]) -> AnyView {
    if findings.is_empty() {
        return note(crate::i18n::t("No problems found.")).into_any();
    }
    let items = findings
        .iter()
        .map(|finding| {
            view! {
                <li class="rounded-lg border border-slate-800 p-3">
                    {chip(finding)}
                    <p class="mt-2 text-sm text-slate-300">{code_hint(finding.code)}</p>
                </li>
            }
        })
        .collect_view();
    view! {<ul class="space-y-2">{items}</ul>}.into_any()
}

fn attempts_table(attempts: &[Attempt]) -> AnyView {
    if attempts.is_empty() {
        return note(crate::i18n::t("No join attempts were recorded.")).into_any();
    }
    let rows = attempts
        .iter()
        .enumerate()
        .map(|(index, attempt)| {
            let candidates = [attempt.host_ms, attempt.reflexive_ms, attempt.relay_ms]
                .map(opt_ms)
                .join(" / ");
            let tone = match attempt.outcome {
                Outcome::Failed => "px-3 py-2 text-rose-300",
                Outcome::Dropped => "px-3 py-2 text-amber-300",
                Outcome::Connected | Outcome::Left => "px-3 py-2 text-emerald-300",
                Outcome::Abandoned | Outcome::Unfinished => "px-3 py-2 text-slate-300",
            };
            let slow = |ms: Option<u32>| {
                if ms.is_some_and(|ms| ms >= thresholds::SLOW_STEP_MS) {
                    TD_BAD
                } else {
                    TD
                }
            };
            view! {
                <tr class="border-t border-slate-800">
                    <td class=TD>{index + 1}</td>
                    <td class=TD>{offset(attempt.at_ms)}</td>
                    <td class=slow(attempt.signaling_ms)>{opt_ms(attempt.signaling_ms)}</td>
                    <td class=TD>{opt_ms(attempt.offer_ms)}</td>
                    <td class=slow(attempt.gathering_ms)>{opt_ms(attempt.gathering_ms)}</td>
                    <td class=TD>{candidates}</td>
                    <td class=TD>{opt_ms(attempt.answer_ms)}</td>
                    <td class=TD>{opt_ms(attempt.connected_ms)}</td>
                    <td class=TD>{opt_num(attempt.held_ms.map(|ms| f64::from(ms) / 1000.0), 1)}</td>
                    <td class=tone>{outcome_label(attempt.outcome)}</td>
                    <td class=TD>{attempt.reason.clone().unwrap_or_else(|| DASH.into())}</td>
                    <td class=TD>{attempt.stage.clone().unwrap_or_else(|| DASH.into())}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        {note(crate::i18n::t("Step times count from the start of each attempt. Candidate times count from the start of gathering. Highlighted steps took 3 seconds or more."))}
        <div class="overflow-x-auto rounded-lg border border-slate-800">
            <table class=TABLE>
                {head([
                    "#",
                    crate::i18n::t("Start (s)"),
                    crate::i18n::t("Signaling (ms)"),
                    crate::i18n::t("Offer (ms)"),
                    crate::i18n::t("Gathering (ms)"),
                    crate::i18n::t("First host / reflexive / relay (ms)"),
                    crate::i18n::t("Answer (ms)"),
                    crate::i18n::t("Connected (ms)"),
                    crate::i18n::t("Held (s)"),
                    crate::i18n::t("Outcome"),
                    crate::i18n::t("Reason"),
                    crate::i18n::t("Stage"),
                ])}
                <tbody>{rows}</tbody>
            </table>
        </div>
    }
    .into_any()
}

fn quality(overview: &Summary) -> impl IntoView + use<> {
    let voice = overview.time_to_voice_ms.map_or_else(
        || crate::i18n::t("Never connected").to_owned(),
        |ms| seconds(f64::from(ms)),
    );
    view! {
        <dl class="grid gap-4 rounded-lg border border-slate-800 p-4 sm:grid-cols-3 lg:grid-cols-5">
            {fact(crate::i18n::t("Time to voice"), voice)}
            {fact(crate::i18n::t("Failed attempts"), overview.failures.to_string())}
            {fact(crate::i18n::t("Drops"), overview.drops.to_string())}
            {fact(crate::i18n::t("Ping (median / max)"), spread(overview.ping_ms, 0, "ms"))}
            {fact(crate::i18n::t("Jitter (median / max)"), spread(overview.jitter_ms, 0, "ms"))}
            {fact(crate::i18n::t("Loss (median / max)"), spread(overview.loss_percent, 1, "%"))}
            {fact(crate::i18n::t("Media path restarts"), overview.ice_restarts.to_string())}
            {fact(crate::i18n::t("Signaling recoveries"), overview.signaling_recoveries.to_string())}
            {fact(crate::i18n::t("Network changes"), overview.network_changes.to_string())}
        </dl>
    }
}

/// One probe in one window: "lost/sent · median · max ms".
fn samples_cell(samples: Option<Samples>, limit_ms: f64) -> impl IntoView {
    let (bad, text) = samples.map_or((false, DASH.to_owned()), |s| {
        (
            s.lost > 0 || s.max_ms.is_some_and(|max| max >= limit_ms),
            format!(
                "{}/{} · {} · {} ms",
                s.lost,
                s.sent,
                opt_num(s.median_ms, 0),
                opt_num(s.max_ms, 0)
            ),
        )
    });
    view! {<td class=if bad { TD_BAD } else { TD }>{text}</td>}
}

fn network(windows: &[NetworkWindow], overview: &Summary) -> impl IntoView + use<> {
    use thresholds::{GATEWAY_MS, PROBE_LOSS_PERCENT, PROBE_SAMPLES, SERVER_MS};
    let legend = view! {
        <ul class="list-disc space-y-1 pl-5 text-sm text-slate-400">
            <li>{crate::i18n::t("Gateway: the home router or Wi-Fi access point, pinged by the system. If it is bad, the problem is the local Wi-Fi or network.")}</li>
            <li>{crate::i18n::t("Server: the voice server, pinged by the system. Gateway fine but server bad points to the internet line or the provider.")}</li>
            <li>{crate::i18n::t("STUN, kept socket: the app's own UDP packets to the server on one long-lived socket. Pings fine but this bad means UDP is being delayed, or the app was starved (see the computer probe).")}</li>
            <li>{crate::i18n::t("STUN, new socket: the first packet of a brand-new UDP socket. Kept socket fine but new sockets losing first packets means something delays new connections.")}</li>
            <li>{crate::i18n::t("Cells read lost/sent · median · max ms. Highlighted cells lost packets or had a high maximum. Negative times are before the first join attempt.")}</li>
        </ul>
    };
    let totals = [
        (crate::i18n::t("Gateway"), overview.gateway, GATEWAY_MS),
        (crate::i18n::t("Server"), overview.server, SERVER_MS),
        (crate::i18n::t("STUN, kept socket"), overview.stun, SERVER_MS),
        (crate::i18n::t("STUN, new socket"), overview.fresh, SERVER_MS),
    ]
    .into_iter()
    .map(|(label, probe, limit)| {
        let Some(probe) = probe else {
            return view! {<tr class="border-t border-slate-800"><td class="px-3 py-2">{label}</td><td class=TD>{DASH}</td><td class=TD>{DASH}</td><td class=TD>{DASH}</td></tr>}.into_any();
        };
        let lossy = probe.lost > 0
            && (probe.sent >= PROBE_SAMPLES || probe.loss_percent() >= PROBE_LOSS_PERCENT);
        let slow = probe.max_ms.is_some_and(|max| max >= limit);
        view! {
            <tr class="border-t border-slate-800">
                <td class="px-3 py-2">{label}</td>
                <td class=if lossy { TD_BAD } else { TD }>{format!("{}/{} · {}%", probe.lost, probe.sent, num(probe.loss_percent(), 1))}</td>
                <td class=TD>{opt_num(probe.median_ms, 0)}</td>
                <td class=if slow { TD_BAD } else { TD }>{opt_num(probe.max_ms, 0)}</td>
            </tr>
        }
        .into_any()
    })
    .collect_view();
    let windows_table = if windows.is_empty() {
        note(crate::i18n::t("This report has no network probe data.")).into_any()
    } else {
        let rows = windows
            .iter()
            .map(|w| {
                view! {
                    <tr class="border-t border-slate-800">
                        <td class=TD>{offset(w.at_ms)}</td>
                        {samples_cell(w.gateway, GATEWAY_MS)}
                        {samples_cell(w.server, SERVER_MS)}
                        {samples_cell(w.stun, SERVER_MS)}
                        {samples_cell(w.fresh, SERVER_MS)}
                    </tr>
                }
            })
            .collect_view();
        view! {
            <div class="max-h-96 overflow-auto rounded-lg border border-slate-800">
                <table class=TABLE>
                    {head([crate::i18n::t("Time (s)"), crate::i18n::t("Gateway"), crate::i18n::t("Server"), crate::i18n::t("STUN, kept socket"), crate::i18n::t("STUN, new socket")])}
                    <tbody>{rows}</tbody>
                </table>
            </div>
        }
        .into_any()
    };
    view! {
        {legend}
        <div class="max-w-2xl overflow-x-auto rounded-lg border border-slate-800">
            <table class=TABLE>
                {head([crate::i18n::t("Whole report"), crate::i18n::t("Lost / sent"), crate::i18n::t("Median (ms)"), crate::i18n::t("Max (ms)")])}
                <tbody>{totals}</tbody>
            </table>
        </div>
        {windows_table}
    }
}

fn lateness_cell(lateness: Option<Lateness>) -> impl IntoView {
    let (bad, text) = lateness.map_or((false, DASH.to_owned()), |l| {
        (
            l.max_ms >= thresholds::LATE_MS,
            format!(
                "{} / {} / {}",
                num(l.median_ms, 1),
                num(l.p99_ms, 1),
                num(l.max_ms, 1)
            ),
        )
    });
    view! {<td class=if bad { TD_BAD } else { TD }>{text}</td>}
}

fn percent_cell(value: Option<f64>, limit: f64) -> impl IntoView {
    let bad = value.is_some_and(|value| value >= limit);
    view! {<td class=if bad { TD_BAD } else { TD }>{opt_num(value, 0)}</td>}
}

fn machine(windows: &[MachineWindow]) -> AnyView {
    if windows.is_empty() {
        return note(crate::i18n::t("This report has no computer probe data.")).into_any();
    }
    let rows = windows
        .iter()
        .map(|w| {
            view! {
                <tr class="border-t border-slate-800">
                    <td class=TD>{offset(w.at_ms)}</td>
                    {lateness_cell(w.thread)}
                    {lateness_cell(w.runtime)}
                    {percent_cell(w.cpu_percent, thresholds::CPU_PERCENT)}
                    {percent_cell(w.process_cpu_percent, f64::INFINITY)}
                    {percent_cell(w.memory_percent, thresholds::MEMORY_PERCENT)}
                </tr>
            }
        })
        .collect_view();
    view! {
        {note(crate::i18n::t("Lateness is how late a 20 ms timer woke up, for a plain thread and for the runtime that drives voice. Highlighted values are 250 ms or more late, or a nearly full processor or memory."))}
        <div class="max-h-96 overflow-auto rounded-lg border border-slate-800">
            <table class=TABLE>
                {head([
                    crate::i18n::t("Time (s)"),
                    crate::i18n::t("Thread lateness (median / p99 / max ms)"),
                    crate::i18n::t("Runtime lateness (median / p99 / max ms)"),
                    crate::i18n::t("CPU %"),
                    crate::i18n::t("App CPU %"),
                    crate::i18n::t("Memory %"),
                ])}
                <tbody>{rows}</tbody>
            </table>
        </div>
    }
    .into_any()
}

fn environment(marks: &[ActivityMark], environment: &Environment) -> impl IntoView + use<> {
    let detection = match environment.activity_detection {
        Some(true) => crate::i18n::t("On").to_owned(),
        Some(false) => crate::i18n::t("Off").to_owned(),
        None => DASH.into(),
    };
    let marks = if marks.is_empty() {
        note(crate::i18n::t("No activity changes were recorded.")).into_any()
    } else {
        let items = marks
            .iter()
            .map(|mark| {
                let label = mark
                    .label
                    .clone()
                    .unwrap_or_else(|| crate::i18n::t("nothing detected").to_owned());
                view! {<li class="font-mono text-sm">{format!("{} s · {label}", offset(mark.at_ms))}</li>}
            })
            .collect_view();
        view! {<ul class="space-y-1">{items}</ul>}.into_any()
    };
    view! {
        <dl class="grid gap-4 rounded-lg border border-slate-800 p-4 sm:grid-cols-3">
            {fact(crate::i18n::t("Network adapter"), environment.adapter.clone().unwrap_or_else(|| DASH.into()))}
            {fact(crate::i18n::t("Logical CPUs"), environment.logical_cpus.map_or_else(|| DASH.into(), |cpus| cpus.to_string()))}
            {fact(crate::i18n::t("Game detection"), detection)}
        </dl>
        {marks}
    }
}

fn timeline(events: &[Event], dropped: u32) -> impl IntoView + use<> {
    let lines = events
        .iter()
        .map(|event| {
            let details = if event.details.is_null() {
                String::new()
            } else {
                serde_json::to_string(&event.details).unwrap_or_default()
            };
            format!("{:>9} s  {}  {details}", offset(event.at_ms), event.name)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let count = events.len();
    let dropped = (dropped > 0).then(|| {
        note(&thiscord_frontend::localized_format!(
            crate::i18n::language(),
            "{} more events did not fit in the report.",
            dropped
        ))
    });
    view! {
        <details class="rounded-lg border border-slate-800 p-4">
            <summary class=format!("cursor-pointer rounded text-sm font-semibold {FOCUS}")>{thiscord_frontend::localized_format!(crate::i18n::language(), "Raw timeline ({} events)", count)}</summary>
            <div class="mt-3 space-y-2">
                {dropped}
                <pre tabindex="0" class="max-h-96 overflow-auto whitespace-pre rounded bg-slate-900 p-3 font-mono text-xs leading-relaxed text-slate-300">{lines}</pre>
            </div>
        </details>
    }
}

// --------------------------------------------------------------- connections

fn connections_table(rows: &[VoiceConnection]) -> impl IntoView + use<> {
    let rows = rows
        .iter()
        .map(|c| {
            let slow = c.answer_ms.is_some_and(|ms| ms >= SLOW_ANSWER_MS);
            let abnormal = c.end_reason.as_deref().is_some_and(|reason| reason != "client_leave");
            let state = match c.ended_at {
                Some(ended) => view! {<td class="px-3 py-2">{crate::i18n::datetime(ended)}</td>}.into_any(),
                None => view! {<td class="px-3 py-2 text-emerald-300">{crate::i18n::t("Ongoing")}</td>}.into_any(),
            };
            let end = match (&c.end_reason, &c.end_stage) {
                (None, _) => DASH.to_owned(),
                (Some(reason), None) => reason.clone(),
                (Some(reason), Some(stage)) => format!("{reason} · {stage}"),
            };
            let rtt = c.round_trip_ms.map_or_else(
                || DASH.into(),
                |r| format!("{} / {}", num(r.min, 0), num(r.max, 0)),
            );
            let packets = match (c.packets_lost, c.packets_received) {
                (None, None) => DASH.to_owned(),
                (lost, received) => format!(
                    "{} / {}",
                    lost.map_or_else(|| DASH.into(), |v| v.to_string()),
                    received.map_or_else(|| DASH.into(), |v| v.to_string())
                ),
            };
            view! {
                <tr class="border-t border-slate-800">
                    <td class="px-3 py-2"><span class="font-medium">{c.display_name.clone()}</span><span class="ml-2 text-slate-500">{format!("@{}", c.username)}</span></td>
                    <td class="px-3 py-2">{crate::i18n::datetime(c.started_at)}</td>
                    <td class=if slow { TD_BAD } else { TD }>{opt_ms(c.answer_ms)}</td>
                    <td class=TD>{opt_ms(c.connected_ms)}</td>
                    {state}
                    <td class=if abnormal { TD_BAD } else { TD }>{end}</td>
                    <td class=TD>{c.ice_restarts}</td>
                    <td class=TD>{rtt}</td>
                    <td class=TD>{opt_num(c.jitter_ms.map(|j| j.max), 0)}</td>
                    <td class=TD>{packets}</td>
                </tr>
            }
        })
        .collect_view();
    view! {
        <div class="max-h-[32rem] overflow-auto rounded-lg border border-slate-800">
            <table class=TABLE>
                {head([
                    crate::i18n::t("Person"),
                    crate::i18n::t("Started"),
                    crate::i18n::t("Answer (ms)"),
                    crate::i18n::t("Connected (ms)"),
                    crate::i18n::t("Ended"),
                    crate::i18n::t("End reason · stage"),
                    crate::i18n::t("Media path restarts"),
                    crate::i18n::t("RTT min / max (ms)"),
                    crate::i18n::t("Jitter max (ms)"),
                    crate::i18n::t("Packets lost / received"),
                ])}
                <tbody>{rows}</tbody>
            </table>
        </div>
    }
}

#[component]
fn RecentConnections(ui: Ui, unsupported: RwSignal<bool>, pulse: RwSignal<Pulse>) -> impl IntoView {
    let rows = RwSignal::new(None::<Vec<VoiceConnection>>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let load = move || {
        if busy.get_untracked() {
            return;
        }
        let Some(token) = ui.token.get_untracked() else {
            return;
        };
        busy.set(true);
        leptos::task::spawn_local(async move {
            let result =
                call::<Vec<VoiceConnection>>(&token, ADMIN_CONNECTIONS_PATH, None, LIST_TIMEOUT_MS)
                    .await;
            if stale(ui, &token, busy) {
                return;
            }
            busy.set(false);
            match result {
                Ok(value) => {
                    error.set(String::new());
                    if rows.with_untracked(|rows| rows.as_ref() != Some(&value)) {
                        rows.set(Some(value));
                    }
                }
                Err(Failure::NotFound) => unsupported.set(true),
                Err(Failure::Text(message)) => error.set(message),
            }
        });
    };
    Effect::new(move |_| {
        pulse.track();
        load();
    });
    view! {
        <div class="space-y-3">
            <h3 class="text-lg font-semibold">{move || crate::i18n::t("Recent voice connections")}</h3>
            <p class="max-w-4xl text-sm text-slate-400">{move || crate::i18n::t("Every voice connection the server saw, newest first. Covers this backend process since its last restart. Highlighted: answers that took 3 seconds or more and connections that ended for a reason other than the person leaving.")}</p>
            <p class="text-sm text-amber-300" role="alert">{move || error.get()}</p>
            {move || rows.get().map(|rows| if rows.is_empty() {
                view! {<p class="text-sm text-slate-400">{crate::i18n::t("No voice connections since the last restart.")}</p>}.into_any()
            } else {
                connections_table(&rows).into_any()
            })}
        </div>
    }
}
