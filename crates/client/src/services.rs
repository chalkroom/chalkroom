//! Forwarded services in the UI: the 🔌 panel (what others share, what this computer's
//! chalkroom-host can share, who is connected) and the prompt a sharer answers when a member
//! asks. The logic is in `session/tunnel.rs`; nothing here is stored.

use crate::i18n::{t, t_replace_1, Language};
use crate::names::pubkey_tag;
use crate::state::{MyServiceUi, ServiceAccess, ServiceOfferUi, ServicePromptUi, ServicesUi};
use leptos::prelude::*;
use std::collections::HashMap;
use wasm_bindgen::JsCast;

#[derive(Clone, Debug)]
pub enum ServiceAction {
    /// Share with the room, asking first for each member.
    Share { id: u8 },
    Stop { id: u8 },
    SetOpen { id: u8, open: bool },
    Allow { id: u8, member: String },
    Deny { id: u8, member: String },
    Revoke { id: u8, member: String },
    Block { member: String },
    Unblock { member: String },
    /// Add a service of this computer or network to the list (not shared yet).
    Add { label: String, address: String },
    /// Take it off the list.
    Remove { id: u8 },
    Request { sharer: String, id: u8 },
    Release { sharer: String, id: u8 },
    /// Open the chalkroom-host dialog.
    GetApp,
    Close,
}

fn member_label(names: ReadSignal<HashMap<String, String>>, pk: &str) -> String {
    let name = names.with_untracked(|n| n.get(pk).cloned()).unwrap_or_default();
    format!("{name} · {}", pubkey_tag(pk))
}

/// How many entries the 🔌 button counts: what others share, plus requests waiting for us.
pub fn badge_count(ui: &ServicesUi) -> usize {
    ui.offers.len() + ui.prompts.len()
}

/// Whether the 🔌 button has anything to open (with the app connected: the list to fill).
pub fn has_any(ui: &ServicesUi) -> bool {
    !ui.offers.is_empty() || !ui.mine.is_empty() || ui.app
}

pub fn modal(
    lang: ReadSignal<Language>,
    services: ReadSignal<ServicesUi>,
    names: ReadSignal<HashMap<String, String>>,
    act: impl Fn(ServiceAction) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    // The add form lives outside the list, so typing survives the list's updates.
    let (address, set_address) = signal(String::new());
    let (label, set_label) = signal(String::new());
    let (bad_address, set_bad_address) = signal(false);
    let can_add = Memo::new(move |_| services.with(|ui| ui.app && ui.mine.len() < protocol::tunnel::MAX_SERVICES));
    let add = move || {
        let typed = address.get_untracked();
        if protocol::tunnel::target_from_input(&typed).is_none() {
            set_bad_address.set(true);
            return;
        }
        set_bad_address.set(false);
        act(ServiceAction::Add { label: label.get_untracked(), address: typed });
        set_address.set(String::new());
        set_label.set(String::new());
    };
    view! {
        <div class="modal-backdrop" on:click=move |_| act(ServiceAction::Close)>
            <div id="services-modal" class="modal-content services-modal" on:click=|ev| ev.stop_propagation()>
                <div class="modal-title-row">
                    <h3>{move || format!("🔌 {}", t(lang.get(), "services_title"))}</h3>
                    <button class="btn btn-secondary" on:click=move |_| act(ServiceAction::Close)>"✕"</button>
                </div>
                <p class="modal-subtext">{move || t(lang.get(), "services_desc")}</p>

                <h4 class="services-heading">{move || t(lang.get(), "services_others")}</h4>
                <div id="service-offers" class="service-list">
                    {move || {
                        let ui = services.get();
                        if ui.offers.is_empty() {
                            view! { <p class="lobby-hint services-none">{move || t(lang.get(), "services_none")}</p> }.into_any()
                        } else {
                            let app = ui.app;
                            ui.offers.into_iter().map(|offer| offer_row(lang, offer, app, names, act)).collect_view().into_any()
                        }
                    }}
                </div>

                <h4 class="services-heading">{move || t(lang.get(), "services_mine")}</h4>
                <div id="my-services" class="service-list">
                    {move || {
                        let ui = services.get();
                        if !ui.app {
                            view! {
                                <p class="lobby-hint services-forward-hint">{move || t(lang.get(), "services_forward_hint")}</p>
                                <button class="btn btn-secondary btn-sm service-get-app-btn" on:click=move |_| act(ServiceAction::GetApp)>
                                    {move || t(lang.get(), "btn_service_get_app")}
                                </button>
                            }.into_any()
                        } else {
                            ui.mine.into_iter().map(|mine| my_row(lang, mine, names, act)).collect_view().into_any()
                        }
                    }}
                </div>
                {move || can_add.get().then(|| view! {
                    <form id="service-add-form" class="service-add-form" autocomplete="off" on:submit=move |ev| {
                        ev.prevent_default();
                        add();
                    }>
                        <input
                            type="text"
                            id="service-add-address"
                            class="lobby-input"
                            autocomplete="off"
                            spellcheck="false"
                            maxlength="300"
                            placeholder=move || t(lang.get(), "service_add_address")
                            prop:value=move || address.get()
                            on:input=move |ev| {
                                set_address.set(event_target_value(&ev));
                                set_bad_address.set(false);
                            }
                        />
                        <input
                            type="text"
                            id="service-add-label"
                            class="lobby-input"
                            autocomplete="off"
                            maxlength="32"
                            placeholder=move || t(lang.get(), "service_add_label")
                            prop:value=move || label.get()
                            on:input=move |ev| set_label.set(event_target_value(&ev))
                        />
                        <button type="submit" id="service-add-btn" class="btn btn-secondary btn-sm">{move || t(lang.get(), "btn_service_add")}</button>
                    </form>
                    {move || bad_address.get().then(|| view! {
                        <p class="lobby-hint service-add-error" role="alert">{move || t(lang.get(), "service_add_bad")}</p>
                    })}
                    <p class="lobby-hint service-add-hint">{move || t(lang.get(), "service_add_hint")}</p>
                })}

                {move || {
                    let blocked = services.with(|ui| ui.blocked.clone());
                    (!blocked.is_empty()).then(|| view! {
                        <h4 class="services-heading">{move || t(lang.get(), "services_blocked")}</h4>
                        <div id="service-blocked" class="service-list">
                            {blocked.into_iter().map(|member| {
                                let name = member_label(names, &member);
                                let pk = member.clone();
                                view! {
                                    <div class="service-user" data-pubkey=member>
                                        <span class="service-user-name">{name}</span>
                                        <button class="btn btn-secondary btn-sm service-unblock-btn" on:click=move |_| act(ServiceAction::Unblock { member: pk.clone() })>
                                            {move || t(lang.get(), "btn_unblock")}
                                        </button>
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                    })
                }}
            </div>
        </div>
    }
}

fn offer_row(
    lang: ReadSignal<Language>,
    offer: ServiceOfferUi,
    app: bool,
    names: ReadSignal<HashMap<String, String>>,
    act: impl Fn(ServiceAction) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let sharer_name = member_label(names, &offer.sharer);
    let by = sharer_name.clone();
    let users = offer.users.to_string();
    let (sharer, id, open) = (offer.sharer.clone(), offer.id, offer.open);
    let request = {
        let sharer = sharer.clone();
        move |_| act(ServiceAction::Request { sharer: sharer.clone(), id })
    };
    let release = {
        let sharer = sharer.clone();
        move |_| act(ServiceAction::Release { sharer: sharer.clone(), id })
    };
    let release_button = move |key: &'static str| {
        let release = release.clone();
        view! {
            <button class="btn btn-secondary btn-sm service-release-btn" on:click=release>{move || t(lang.get(), key)}</button>
        }
    };
    let action = match offer.access {
        _ if !app => view! {
            <span class="service-note">{move || t(lang.get(), "service_needs_app")}</span>
            <button class="btn btn-secondary btn-sm service-get-app-btn" on:click=move |_| act(ServiceAction::GetApp)>
                {move || t(lang.get(), "btn_service_get_app")}
            </button>
        }
        .into_any(),
        ServiceAccess::None if !offer.linked => {
            view! { <span class="service-note">{move || t(lang.get(), "service_needs_link")}</span> }.into_any()
        }
        ServiceAccess::None => view! {
            <button class="btn btn-call btn-sm service-request-btn" on:click=request>
                {move || t(lang.get(), if open { "btn_service_connect" } else { "btn_service_request" })}
            </button>
        }
        .into_any(),
        ServiceAccess::Requested => view! {
            <span class="service-note service-waiting">{move || t_replace_1(lang.get(), "service_waiting", "{name}", &sharer_name)}</span>
            {release_button("btn_cancel")}
        }
        .into_any(),
        ServiceAccess::Starting => view! {
            <span class="service-note">{move || t(lang.get(), "service_starting")}</span>
            {release_button("btn_agent_disconnect")}
        }
        .into_any(),
        ServiceAccess::Ready(port) => {
            // Loopback on this computer: the viewer's own chalkroom-host listens there.
            let url = format!("http://127.0.0.1:{port}");
            view! {
                <span class="service-note">{move || t(lang.get(), "service_ready")}</span>
                <a class="service-link" href=url.clone() target="_blank" rel="noopener noreferrer">{url.clone()}</a>
                {release_button("btn_agent_disconnect")}
            }
            .into_any()
        }
    };
    view! {
        <div class="service-row service-offer" data-sharer=offer.sharer.clone() data-service=offer.id.to_string()>
            <div class="service-head">
                <span class="service-label">{offer.label.clone()}</span>
                <span class="service-by">{move || t_replace_1(lang.get(), "service_by", "{name}", &by)}</span>
                <span class="history-badge service-mode" data-open=open.to_string()>
                    {move || t(lang.get(), if open { "service_mode_open" } else { "service_mode_ask" })}
                </span>
                <span class="service-count">{move || t_replace_1(lang.get(), "service_users", "{n}", &users)}</span>
            </div>
            <div class="service-actions">{action}</div>
        </div>
    }
}

fn my_row(
    lang: ReadSignal<Language>,
    mine: MyServiceUi,
    names: ReadSignal<HashMap<String, String>>,
    act: impl Fn(ServiceAction) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let id = mine.id;
    let label = mine.label.clone();
    let is_open = mine.shared == Some(true);
    let toggle_id = format!("service-open-{id}");
    let on_toggle = move |ev: leptos::ev::Event| {
        let want = event_target_checked(&ev);
        // Opening it to everyone is the one step that needs a second look.
        let sure = !want
            || window()
                .confirm_with_message(&t_replace_1(lang.get_untracked(), "service_open_confirm", "{name}", &label))
                .unwrap_or(false);
        if sure {
            act(ServiceAction::SetOpen { id, open: want });
        } else if let Some(input) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) {
            input.set_checked(false);
        }
    };
    let controls = match mine.shared {
        None => view! {
            <button class="btn btn-call btn-sm service-share-btn" on:click=move |_| act(ServiceAction::Share { id })>
                {move || t(lang.get(), "btn_service_share")}
            </button>
            <button class="btn btn-secondary btn-sm service-remove-btn" on:click=move |_| act(ServiceAction::Remove { id })>
                {move || t(lang.get(), "btn_service_revoke")}
            </button>
        }
        .into_any(),
        Some(_) => view! {
            <label class="lobby-check service-open-check" for=toggle_id.clone()>
                <input type="checkbox" id=toggle_id.clone() class="service-open-toggle" prop:checked=is_open on:change=on_toggle />
                <span>{move || t(lang.get(), "service_open_label")}</span>
            </label>
            <button class="btn btn-secondary btn-sm service-stop-btn" on:click=move |_| act(ServiceAction::Stop { id })>
                {move || t(lang.get(), "folder_stop")}
            </button>
        }
        .into_any(),
    };
    let users = mine
        .users
        .iter()
        .map(|member| {
            let name = member_label(names, member);
            let (revoke_pk, block_pk) = (member.clone(), member.clone());
            view! {
                <div class="service-user" data-pubkey=member.clone()>
                    <span class="service-user-name">{name}</span>
                    <button class="btn btn-secondary btn-sm service-revoke-btn" on:click=move |_| act(ServiceAction::Revoke { id, member: revoke_pk.clone() })>
                        {move || t(lang.get(), "btn_service_revoke")}
                    </button>
                    <button class="btn btn-secondary btn-sm service-block-btn" on:click=move |_| act(ServiceAction::Block { member: block_pk.clone() })>
                        {move || t(lang.get(), "btn_block")}
                    </button>
                </div>
            }
        })
        .collect_view();
    view! {
        <div class="service-row my-service" data-service=id.to_string() data-shared=mine.shared.is_some().to_string()>
            <div class="service-head">
                <span class="service-label">{mine.label.clone()}</span>
                // The address is for the sharer's eyes: the room is told the label only.
                <span class="service-target">{mine.target.clone()}</span>
            </div>
            <div class="service-actions">{controls}</div>
            <div class="service-users">{users}</div>
        </div>
    }
}

/// A member asks to use one of our services: Allow, Deny, or Block them for the session.
pub fn prompt(
    lang: ReadSignal<Language>,
    prompt: ServicePromptUi,
    names: ReadSignal<HashMap<String, String>>,
    act: impl Fn(ServiceAction) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let who = member_label(names, &prompt.member);
    let (id, label) = (prompt.service, prompt.label.clone());
    let (allow_pk, deny_pk, block_pk) = (prompt.member.clone(), prompt.member.clone(), prompt.member.clone());
    view! {
        <div class="control-prompt service-prompt" role="alertdialog" data-pubkey=prompt.member.clone() data-service=id.to_string()>
            <p class="control-prompt-text">
                {move || t_replace_1(lang.get(), "service_prompt", "{name}", &who).replace("{service}", &label)}
            </p>
            <p class="control-prompt-warning">{move || t(lang.get(), "service_prompt_warning")}</p>
            <div class="control-prompt-actions">
                <button class="btn btn-call btn-sm service-allow-btn" on:click=move |_| act(ServiceAction::Allow { id, member: allow_pk.clone() })>
                    {move || t(lang.get(), "btn_allow")}
                </button>
                <button class="btn btn-secondary btn-sm service-deny-btn" on:click=move |_| act(ServiceAction::Deny { id, member: deny_pk.clone() })>
                    {move || t(lang.get(), "btn_deny")}
                </button>
                <button class="btn btn-secondary btn-sm service-block-btn" on:click=move |_| act(ServiceAction::Block { member: block_pk.clone() })>
                    {move || t(lang.get(), "btn_block")}
                </button>
            </div>
        </div>
    }
}
