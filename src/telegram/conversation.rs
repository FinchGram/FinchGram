//! The open chat: its tabs (Workbench), its messages, writing, and what the chat menu does (mute,
//! pin, copy its id).
//!
//! TDLib is told which chat is open (openChat, closeChat): supergroups and channels send their
//! updates only while open. The messages of the open chat are marked as seen as they arrive
//! (viewMessages), which is what marks them read, and while the user writes, the chat sees that we
//! are typing (sendChatAction); that is what Telegram's own apps do, and FinchGram does not do
//! otherwise (Telegram's API terms). Channels show Telegram's sponsored messages, marked as seen
//! once shown. The pictures of photos, videos and GIFs are downloaded when a page shows their
//! message.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use serde_json::json;
use slint::ComponentHandle;

use super::api::{self, ChatList, ChatType, Messages, SponsoredMessages, SupergroupFullInfo};
use super::store::{self, History};
use super::{Error, actions, admin, bots, drafts, errors, files, reactions, send, topics, Slot};
use crate::images;
use crate::{Conversation, MainWindow};

thread_local! {
    /// Messages that arrived in an account's open chat while the window was in the background, or
    /// the account was not in front: the account, the chat, the messages.
    static UNSEEN: RefCell<Vec<(Slot, i64, Vec<i64>)>> = const { RefCell::new(Vec::new()) };
    /// The chat last told that we are typing, and when.
    static TYPING: Cell<Option<(i64, Instant)>> = const { Cell::new(None) };
}

/// The window came to the front: what arrived in the open chat meanwhile is seen now, in one
/// request (a busy chat gathers thousands of messages in a day). Messages of a chat that is no
/// longer open stay unread.
pub fn window_came_to_front() {
    // The account in front's; another account's wait for it to come to the front (mod.rs).
    let slot = super::context();
    let unseen = UNSEEN.with(|unseen| {
        let mut unseen = unseen.borrow_mut();
        let (mine, others): (Vec<_>, Vec<_>) = std::mem::take(&mut *unseen).into_iter().partition(|(kept, _, _)| *kept == slot);
        *unseen = others;
        mine
    });
    let Some(open) = open_chat() else { return };
    let mut seen: Vec<i64> = unseen.into_iter().filter(|(_, chat_id, _)| *chat_id == open).flat_map(|(_, _, ids)| ids).collect();
    seen.sort_unstable();
    seen.dedup();
    if !seen.is_empty() {
        view(open, seen);
    }
}

/// How many messages one getChatHistory asks for, and how many a chat shows at least when opened.
const PAGE: i32 = 50;
const ENOUGH: usize = 30;
/// Chats kept open in tabs at most; the oldest tab closes to make room.
const TABS: usize = 12;
/// Muting "forever": TDLib takes any time longer than a year as that.
const MUTE_FOREVER: i32 = i32::MAX;
/// Others see that we are typing for a few seconds after they are told (store::TYPING_LASTS);
/// while the user goes on writing, they are told again after this long, as Telegram's own apps do.
const TYPING_SAID_EVERY: Duration = Duration::from_secs(5);

pub fn connect(ui: &MainWindow) {
    let conversation = ui.global::<Conversation>();
    conversation.on_open(|id| {
        if let Ok(id) = id.parse() {
            open(id);
        }
    });
    conversation.on_close(|id| {
        if let Ok(id) = id.parse() {
            close(id);
        }
    });
    conversation.on_close_others(|id| {
        if let Ok(id) = id.parse() {
            close_others(id);
        }
    });
    conversation.on_close_all(close_all);
    conversation.on_send(|text| write(&text));
    conversation.on_edited(|words| edited(&words));
    conversation.on_load_older(load_older);
    conversation.on_load_newer(load_newer);
    conversation.on_reached_end(reached_end);
    conversation.on_retry(|id| {
        if let (Ok(id), Some(chat_id)) = (id.parse::<i64>(), open_chat()) {
            let request = json!({ "@type": "resendMessages", "chat_id": chat_id, "message_ids": [id], "quote": null, "paid_message_star_count": 0 });
            send(request, |answer| log_error("resend a message", answer));
        }
    });
    conversation.on_open_sponsored(|id| {
        if let Ok(id) = id.parse() {
            open_sponsored(id);
        }
    });
    // A message of ours that failed, or one still on its way: deleted, which also stops its upload.
    conversation.on_discard(|id| delete_own(&id));
    conversation.on_cancel_upload(|id| delete_own(&id));
    conversation.on_file_action(|id| {
        if let Ok(id) = id.parse() {
            file_action(id);
        }
    });
    conversation.on_toggle_mute(|| {
        if let Some(chat_id) = open_chat() {
            toggle_mute(chat_id);
        }
    });
    conversation.on_toggle_pin(|| {
        if let Some(chat_id) = open_chat() {
            toggle_pin(chat_id);
        }
    });
    conversation.on_copy_id(|| {
        if let Some(chat_id) = open_chat() {
            actions::copy_id(&chat_id.to_string());
        }
    });
    conversation.on_open_link(|url| open_link(&url));
    conversation.on_load_picture(|id| {
        if let Ok(id) = id.parse() {
            load_picture(id);
        }
    });
}

/// A message of the open chat with a photo, a video or a GIF is in view: download its picture and
/// decode it, then its row shows it instead of the tiny preview.
fn load_picture(message_id: i64) {
    let file = store::with(|store| {
        let chat_id = store.open?;
        let message = store.histories.get(&chat_id)?.messages.get(&message_id)?;
        // A self-destructing one keeps its blur until the user opens it (viewer.rs).
        if store::is_secret(&message.content) {
            return None;
        }
        store::picture(&message.content)
            .or_else(|| store::sticker_picture(&message.content))
            .or_else(|| store::round_picture(&message.content))?
            .file
            .cloned()
    })
    .flatten();
    if let Some(file) = file {
        fetch_picture(file, files::ON_SCREEN);
    }
}

/// Download a picture and decode it into the store, unless it is there already; the rows and the
/// media viewer then show it.
pub fn fetch_picture(file: super::api::File, priority: i32) {
    if store::with(|store| store.pictures.contains(&file.id)).unwrap_or(true) {
        return;
    }
    let id = file.id;
    files::download(&file, priority, move |path| {
        images::load(path, move |picture| {
            let Some(picture) = picture else { return };
            store::with(|store| {
                store.pictures.insert(id, picture);
                store.dirty.conversation = true;
                store.dirty.viewer = true;
            });
            store::refresh();
        });
    });
}

fn open_chat() -> Option<i64> {
    store::with(|store| store.open).flatten()
}

/// Saved Messages, the chat with oneself, for `then`: as TDLib has it, or made first
/// (createPrivateChat) when the account has not used it yet. The fixed row above the lists and the
/// forward picker offer it before it exists.
pub fn with_saved_messages(then: impl FnOnce(i64) + 'static) {
    let Some((me, known)) = store::with(|store| (store.my_id, store.chats.contains_key(&store.my_id))) else { return };
    if me == 0 {
        return;
    }
    if known {
        then(me);
        return;
    }
    send(json!({ "@type": "createPrivateChat", "user_id": me, "force": false }), move |answer| match answer {
        Ok(chat) => match chat["id"].as_i64() {
            Some(chat_id) if store::with(|store| store.chats.contains_key(&chat_id)).unwrap_or(false) => then(chat_id),
            _ => eprintln!("telegram: Saved Messages was made, but TDLib did not send the chat"),
        },
        Err(err) => log_error("open Saved Messages", Err(err)),
    });
}

/// Bring `chat_id` to the front: its tab (opened if needed), its messages.
pub fn open(chat_id: i64) {
    // Saved Messages is offered before the account has the chat: TDLib makes it, then it opens.
    let (me, known) = store::with(|store| (store.my_id, store.chats.contains_key(&chat_id))).unwrap_or((0, false));
    if !known && chat_id != 0 && chat_id == me {
        with_saved_messages(open);
        return;
    }
    let Some((previous, needs_history, kind)) = store::with(|store| {
        let chat = store.chats.get(&chat_id)?;
        let kind = chat.kind;
        let previous = store.open.replace(chat_id);
        if !store.tabs.contains(&chat_id) {
            store.tabs.push(chat_id);
            // Only the front chat is open in TDLib, so the oldest tab just goes.
            if store.tabs.len() > TABS {
                let oldest = store.tabs.remove(0);
                store.histories.remove(&oldest);
                store.sponsored.remove(&oldest);
            }
        }
        // The chat opens at its end, with the newest messages: a history left around an older
        // message (a search match) is loaded anew.
        let needs_history = match store.histories.get_mut(&chat_id) {
            Some(history) if !history.has_newer => {
                history.shown = store::SHOWN;
                false
            }
            _ => true,
        };
        store.dirty.chats = true;
        store.dirty.conversation = true;
        store.dirty.scroll_to_end = true;
        Some((previous, needs_history, kind))
    })
    .flatten() else {
        return;
    };

    if previous != Some(chat_id) {
        // The words left in the composer stay with the chat that leaves (drafts.rs).
        if let Some(previous) = previous {
            drafts::leaving(previous);
        }
        actions::chat_changed(Some(chat_id));
        reactions::chat_changed();
        super::viewer::chat_changed();
        super::voice::chat_changed();
        super::chat_info::chat_changed();
        super::live::chat_changed();
        if let Some(previous) = previous {
            send(json!({ "@type": "closeChat", "chat_id": previous }), |_| {});
        }
        send(json!({ "@type": "openChat", "chat_id": chat_id }), |answer| log_error("open a chat", answer));
    }
    super::with_ui(|ui| ui.global::<crate::Conversation>().set_send_error(slint::SharedString::new()));

    // A group with topics opens on its list of topics (topics.rs), not on messages.
    if topics::chat_opened(chat_id) {
    } else if needs_history {
        store::with(|store| {
            store.histories.insert(chat_id, History { has_older: true, ..History::default() });
        });
        load_history(chat_id, 0, None);
    } else {
        view_newest(chat_id);
    }
    drafts::entering(chat_id);
    if let ChatType::Supergroup { supergroup_id, is_channel } = kind {
        // The member count, which the supergroup itself mostly leaves at 0; and the commands of
        // the group's bots (bots.rs).
        send(json!({ "@type": "getSupergroupFullInfo", "supergroup_id": supergroup_id }), move |answer| {
            let Ok(Ok(info)) = answer.map(serde_json::from_value::<SupergroupFullInfo>) else { return };
            store::with(|store| {
                store.supergroup_members.insert(supergroup_id, info.member_count);
                store.group_commands.insert(chat_id, info.bot_commands);
                store.dirty.chats = true;
                store.dirty.header = true;
            });
            store::refresh();
        });
        if is_channel {
            load_sponsored(chat_id);
        }
    }
    bots::chat_opened(chat_id);
    admin::slow_mode_changed();
    protect_window();
    store::refresh();
}

/// The messages of a chat (or of its open topic) from `from_message_id` up, for topics.rs.
pub(super) fn load_history_from(chat_id: i64, from_message_id: i64) {
    load_history(chat_id, from_message_id, None);
}

/// The window may be captured (screenshots, screen recordings) unless the chat in front protects
/// its content, as Telegram's own apps keep it: then the system shows the window blank in captures
/// (src/platform/). Called whenever the chat in front changes, or its protection does.
pub fn protect_window() {
    let protected = store::with(|store| store.open.and_then(|id| store.chats.get(&id)).is_some_and(|chat| chat.has_protected_content)).unwrap_or(false);
    super::with_ui(|ui| crate::platform::set_window_capturable(ui.window(), !protected));
}

/// The chat with a person (a contact, someone found), made by TDLib when the account has none yet
/// (createPrivateChat), and brought to the front.
pub(super) fn open_user(user_id: i64) {
    send(json!({ "@type": "createPrivateChat", "user_id": user_id, "force": false }), move |answer| match answer {
        Ok(chat) => {
            if let Some(chat_id) = chat["id"].as_i64() {
                open(chat_id);
            }
        }
        Err(err) => log_error("open a chat with a user", Err(err)),
    });
}

/// Bring a chat to the front at one of its messages (a message the search found): the chat opens,
/// and the view goes to the message once the chat's first page is here (actions.rs finds it
/// among the messages loaded, or loads the page around it).
pub(super) fn open_at(chat_id: i64, message_id: i64) {
    open(chat_id);
    once_loaded(chat_id, 50, move || actions::jump(message_id));
}

/// Run `then` once no page of `chat_id` is on its way, looking again every 100 ms up to `tries`;
/// not at all once another chat is in front.
fn once_loaded(chat_id: i64, tries: u32, then: impl FnOnce() + 'static) {
    let state = store::with(|store| (store.open == Some(chat_id), store.histories.get(&chat_id).is_some_and(|history| history.loading)));
    match state {
        Some((true, true)) if tries > 0 => {
            slint::Timer::single_shot(Duration::from_millis(100), move || once_loaded(chat_id, tries - 1, then));
        }
        Some((true, false)) => then(),
        _ => {}
    }
}

/// Close a tab. When it was the front one, the tab next to it comes to the front.
pub(super) fn close(chat_id: i64) {
    enum Then {
        Nothing,
        Open(i64),
        ShowNone,
    }
    drafts::leaving(chat_id);
    let then = store::with(|store| {
        let Some(index) = store.tabs.iter().position(|id| *id == chat_id) else { return Then::Nothing };
        store.tabs.remove(index);
        store.histories.remove(&chat_id);
        store.sponsored.remove(&chat_id);
        store.dirty.chats = true;
        if store.open != Some(chat_id) {
            return Then::Nothing;
        }
        store.open = None;
        store.dirty.conversation = true;
        match store.tabs.get(index).or_else(|| store.tabs.last()) {
            Some(next) => Then::Open(*next),
            None => Then::ShowNone,
        }
    })
    .unwrap_or(Then::Nothing);
    if !matches!(then, Then::Nothing) {
        send(json!({ "@type": "closeChat", "chat_id": chat_id }), |_| {});
    }
    match then {
        Then::Open(next) => open(next),
        Then::ShowNone => {
            actions::chat_changed(None);
            super::live::chat_changed();
            protect_window();
            store::refresh();
        }
        Then::Nothing => store::refresh(),
    }
}

/// Keep only the tab of `keep`, which comes to the front. The others just go: only the front one is
/// open in TDLib, and bringing `keep` to the front closes it there.
fn close_others(keep: i64) {
    let front = store::with(|store| {
        if !store.tabs.contains(&keep) {
            return None;
        }
        let closed: Vec<i64> = store.tabs.iter().copied().filter(|id| *id != keep).collect();
        store.tabs.retain(|id| *id == keep);
        for id in closed {
            store.histories.remove(&id);
            store.sponsored.remove(&id);
        }
        store.dirty.chats = true;
        Some(store.open)
    })
    .flatten();
    match front {
        Some(Some(front_chat)) if front_chat == keep => store::refresh(),
        Some(_) => open(keep),
        None => {}
    }
}

/// Close every tab: no chat is open.
fn close_all() {
    let Some(front) = store::with(|store| {
        for id in std::mem::take(&mut store.tabs) {
            store.histories.remove(&id);
            store.sponsored.remove(&id);
        }
        store.dirty.chats = true;
        store.dirty.conversation = true;
        store.open.take()
    }) else {
        return;
    };
    if let Some(chat_id) = front {
        send(json!({ "@type": "closeChat", "chat_id": chat_id }), |_| {});
    }
    actions::chat_changed(None);
    super::live::chat_changed();
    protect_window();
    store::refresh();
}

/// Ask for messages before `from_message_id` (0: the newest), then `then`. A first page that comes
/// back short (TDLib answers from its database first) asks again until the chat has enough to fill
/// the view.
fn load_history(chat_id: i64, from_message_id: i64, then: Option<Box<dyn FnOnce()>>) {
    let asked = store::with(|store| {
        let history = store.histories.get_mut(&chat_id)?;
        if history.loading {
            return None;
        }
        history.loading = true;
        Some(())
    })
    .flatten();
    if asked.is_none() {
        return;
    }
    store::with(|store| store.dirty.conversation = true);
    // In a group with topics, the rows are one topic's (topics.rs).
    let topic = store::with(|store| store.histories.get(&chat_id).and_then(|history| history.topic_id)).flatten();
    let request = match topic {
        Some(forum_topic_id) => json!({
            "@type": "getForumTopicHistory", "chat_id": chat_id, "forum_topic_id": forum_topic_id, "from_message_id": from_message_id,
            "offset": 0, "limit": PAGE,
        }),
        None => json!({
            "@type": "getChatHistory", "chat_id": chat_id, "from_message_id": from_message_id,
            "offset": 0, "limit": PAGE, "only_local": false,
        }),
    };
    send(request, move |answer| {
        let messages = read_messages(answer, "load a chat's history");
        let ids: Vec<i64> = messages.iter().map(|message| message.id).collect();
        let next = store::with(|store| {
            let open = store.open == Some(chat_id);
            let history = store.histories.get_mut(&chat_id)?;
            history.loading = false;
            // The answer may hold the message it started from: older ones are what is new.
            let older = messages.iter().filter(|message| from_message_id == 0 || message.id < from_message_id).count();
            history.has_older = older > 0;
            for message in messages {
                history.messages.insert(message.id, message);
            }
            // A page asked for from the top of the view is shown; the first page is shown anyway.
            if from_message_id != 0 {
                history.shown += older;
            }
            let oldest = history.messages.keys().next().copied();
            let more = from_message_id == 0 && history.has_older && history.messages.len() < ENOUGH;
            store.dirty.conversation = open;
            store.dirty.scroll_to_end = open && from_message_id == 0;
            Some((open, if more { oldest } else { None }))
        })
        .flatten();
        store::refresh();
        if let Some(then) = then {
            then();
        }
        let Some((open, more)) = next else { return };
        if open && from_message_id == 0 && !ids.is_empty() {
            view(chat_id, ids);
        }
        if let Some(oldest) = more {
            load_history(chat_id, oldest, None);
        }
    });
}

/// getChatHistory's answer as messages, oldest first; none when it failed (said on stderr).
fn read_messages(answer: Result<serde_json::Value, Error>, doing: &str) -> Vec<api::Message> {
    match answer.map(serde_json::from_value::<Messages>) {
        Ok(Ok(messages)) => messages.messages.into_iter().flatten().collect(),
        Ok(Err(err)) => {
            eprintln!("telegram: cannot read a chat's history: {err}");
            Vec::new()
        }
        Err(err) => {
            log_error(doing, Err(err));
            Vec::new()
        }
    }
}

/// The view reached the top: older messages. Those here already but not shown (the rows show
/// [`store::SHOWN`] at the end) come first, a page at a time and at once; then TDLib's.
fn load_older() {
    enum Then {
        Nothing,
        Shown,
        Load(i64, i64),
    }
    let then = store::with(|store| {
        let Some(chat_id) = store.open else { return Then::Nothing };
        let Some(history) = store.histories.get_mut(&chat_id) else { return Then::Nothing };
        if history.hides_older() {
            history.shown += PAGE as usize;
            store.dirty.conversation = true;
            return Then::Shown;
        }
        if !history.has_older || history.loading {
            return Then::Nothing;
        }
        match history.messages.keys().next() {
            Some(oldest) => Then::Load(chat_id, *oldest),
            None => Then::Nothing,
        }
    })
    .unwrap_or(Then::Nothing);
    match then {
        Then::Shown => store::refresh(),
        Then::Load(chat_id, oldest) => load_history(chat_id, oldest, None),
        Then::Nothing => {}
    }
}

/// The view is back at the end of the chat: the rows go back to the newest messages alone, so that
/// what follows (new messages, pictures) costs as little as at the start. Nothing on screen moves.
/// While the rows are around an older message, the end of the rows is not the end of the chat:
/// the next newer page comes instead.
fn reached_end() {
    if store::with(|store| store.histories.get(&store.open?).map(|history| history.has_newer)).flatten() == Some(true) {
        load_newer();
        return;
    }
    let shrunk = store::with(|store| {
        let history = store.histories.get_mut(&store.open?)?;
        if history.shown <= store::SHOWN {
            return None;
        }
        history.shown = store::SHOWN;
        store.dirty.conversation = true;
        Some(())
    })
    .flatten();
    if shrunk.is_some() {
        store::refresh();
    }
}

/// Let the rows of `chat_id` reach back to `message_id`, when it is here (a reply's original, a
/// picture the media viewer locates). True when the rows changed for it, and are laid out anew.
pub fn show_from(chat_id: i64, message_id: i64) -> bool {
    let extended = store::with(|store| {
        let history = store.histories.get_mut(&chat_id)?;
        let extended = history.show_from(message_id);
        store.dirty.conversation |= extended && store.open == Some(chat_id);
        Some(extended)
    })
    .flatten()
    .unwrap_or(false);
    if extended {
        store::refresh();
    }
    extended
}

/// Load the page before the oldest message loaded, then `then` (a reply's original is looked for).
pub fn load_older_then(chat_id: i64, then: impl FnOnce() + 'static) {
    let state = store::with(|store| {
        let history = store.histories.get(&chat_id)?;
        Some((history.loading, history.has_older, *history.messages.keys().next()?))
    })
    .flatten();
    match state {
        // A page is on its way already: after it.
        Some((true, _, _)) => slint::Timer::single_shot(Duration::from_millis(200), move || load_older_then(chat_id, then)),
        Some((false, true, oldest)) => load_history(chat_id, oldest, Some(Box::new(then))),
        _ => {}
    }
}

/// The page around `message_id` (a search match, a reply's original far above) takes the place of
/// the messages here, so that the rows show it: the view is then up in the chat, older pages come
/// as before, and newer ones as it comes down (`load_newer`), until the end. `then` runs once the
/// rows are laid out anew, whether or not the message was found (deleted meanwhile).
pub fn load_around(chat_id: i64, message_id: i64, then: impl FnOnce() + 'static) {
    let asked = store::with(|store| {
        let history = store.histories.get_mut(&chat_id)?;
        if history.loading {
            return None;
        }
        history.loading = true;
        Some(())
    })
    .flatten();
    if asked.is_none() {
        // A page is on its way already: after it.
        slint::Timer::single_shot(Duration::from_millis(200), move || load_around(chat_id, message_id, then));
        return;
    }
    // Some newer messages above it in the answer, the message, then older ones.
    let request = json!({
        "@type": "getChatHistory", "chat_id": chat_id, "from_message_id": message_id,
        "offset": -(PAGE / 2), "limit": PAGE, "only_local": false,
    });
    send(request, move |answer| {
        let messages = read_messages(answer, "load the messages around one");
        let found = messages.iter().any(|message| message.id == message_id);
        store::with(|store| {
            let last = store.chats.get(&chat_id).and_then(|chat| chat.last_message.as_ref()).map(|message| message.id);
            let open = store.open == Some(chat_id);
            let history = store.histories.get_mut(&chat_id)?;
            history.loading = false;
            if !found {
                return None;
            }
            let newest = messages.iter().map(|message| message.id).max();
            let older = messages.iter().filter(|message| message.id < message_id).count();
            history.messages = messages.into_iter().map(|message| (message.id, message)).collect();
            history.has_older = older > 0;
            history.has_newer = last.is_none_or(|last| newest.is_some_and(|newest| newest < last));
            history.shown = store::SHOWN;
            store.dirty.conversation = open;
            Some(())
        });
        store::refresh();
        then();
    });
}

/// The view nears the end of rows that are around an older message: the page after the newest
/// here. Back at the chat's end, the rows are the chat's end again (`has_newer` goes).
fn load_newer() {
    let Some((chat_id, newest)) = store::with(|store| {
        let chat_id = store.open?;
        let history = store.histories.get_mut(&chat_id)?;
        if !history.has_newer || history.loading {
            return None;
        }
        history.loading = true;
        Some((chat_id, *history.messages.keys().next_back()?))
    })
    .flatten() else {
        return;
    };
    let request = json!({
        "@type": "getChatHistory", "chat_id": chat_id, "from_message_id": newest,
        "offset": -(PAGE - 1), "limit": PAGE, "only_local": false,
    });
    send(request, move |answer| {
        let messages = read_messages(answer, "load newer messages");
        let newer: Vec<i64> = messages.iter().filter(|message| message.id > newest).map(|message| message.id).collect();
        let open = store::with(|store| {
            let last = store.chats.get(&chat_id).and_then(|chat| chat.last_message.as_ref()).map(|message| message.id);
            let open = store.open == Some(chat_id);
            let history = store.histories.get_mut(&chat_id)?;
            history.loading = false;
            let top = newer.iter().max().copied().unwrap_or(newest);
            history.has_newer = !newer.is_empty() && last.is_none_or(|last| top < last);
            for message in messages {
                history.messages.insert(message.id, message);
            }
            // The rows being read stay; the newer ones join below them (ChatScroll holds the top).
            history.shown += newer.len();
            store.dirty.conversation = open;
            Some(open)
        })
        .flatten();
        if open == Some(true) && !newer.is_empty() {
            super::with_ui(|ui| {
                let conversation = ui.global::<Conversation>();
                conversation.set_newer_loads(conversation.get_newer_loads() + 1);
            });
        }
        store::refresh();
        if open == Some(true) && !newer.is_empty() {
            view(chat_id, newer);
        }
    });
}

/// Rows around an older message go back to the end of the chat, loaded anew: for a message sent
/// from there, which shows itself at the end.
pub fn back_to_end(chat_id: i64) {
    let around = store::with(|store| store.histories.get(&chat_id).map(|history| history.has_newer)).flatten();
    if around != Some(true) {
        return;
    }
    store::with(|store| {
        store.histories.insert(chat_id, History { has_older: true, ..History::default() });
        store.dirty.conversation = store.open == Some(chat_id);
    });
    load_history(chat_id, 0, None);
}

/// Fetch the messages replies answer that are not in the history, by chat and message, once each;
/// a reply to one that was deleted then says so.
pub fn load_replied(missing: Vec<(i64, i64)>) {
    for key in missing {
        let new = store::with(|store| store.asking_replies.insert(key)).unwrap_or(false);
        if !new {
            continue;
        }
        let (chat_id, message_id) = key;
        send(json!({ "@type": "getMessage", "chat_id": chat_id, "message_id": message_id }), move |answer| {
            let found = match answer {
                Ok(message) => match serde_json::from_value::<api::Message>(message) {
                    Ok(message) => Some(Some(message)),
                    Err(err) => {
                        eprintln!("telegram: cannot read a replied message: {err}");
                        None
                    }
                },
                Err(Error::Telegram { code: 404, .. }) => Some(None),
                Err(Error::Telegram { .. }) => None,
                Err(Error::Stopped) => {
                    // Asked again at the next refresh.
                    store::with(|store| store.asking_replies.remove(&key));
                    None
                }
            };
            if let Some(found) = found {
                store::with(|store| {
                    store.replied.insert(key, found);
                    store.dirty.conversation = store.open == Some(chat_id);
                });
                store::refresh();
            }
        });
    }
}

/// The chat came back to the front: what arrived meanwhile is seen now.
fn view_newest(chat_id: i64) {
    let ids = store::with(|store| {
        store.histories.get(&chat_id).map(|history| history.messages.keys().rev().take(PAGE as usize).copied().collect::<Vec<_>>())
    })
    .flatten()
    .unwrap_or_default();
    if !ids.is_empty() {
        view(chat_id, ids);
    }
}

/// The messages are on the screen of the open chat. While the window is in the background, or the
/// live streams' view covers the chat (live.rs), they are not seen yet: they wait until it comes to
/// the front, as in Telegram's own apps.
pub fn view(chat_id: i64, message_ids: Vec<i64>) {
    if !super::window_is_in_front() || !super::is_front() || super::live::covers_chat() {
        UNSEEN.with(|unseen| unseen.borrow_mut().push((super::context(), chat_id, message_ids)));
        return;
    }
    let request = json!({
        "@type": "viewMessages", "chat_id": chat_id, "message_ids": message_ids,
        "source": { "@type": "messageSourceChatHistory" }, "force_read": false,
    });
    send(request, |answer| log_error("mark messages as seen", answer));
    topics::seen(chat_id, &message_ids);
}

fn load_sponsored(chat_id: i64) {
    send(json!({ "@type": "getChatSponsoredMessages", "chat_id": chat_id }), move |answer| {
        let Ok(Ok(sponsored)) = answer.map(serde_json::from_value::<SponsoredMessages>) else { return };
        let shown = sponsored.messages.first().map(|message| message.message_id);
        store::with(|store| {
            store.sponsored.insert(chat_id, sponsored.messages);
            store.dirty.conversation = store.open == Some(chat_id);
        });
        store::refresh();
        // The channel opens at its newest post, and the sponsored message is under it, whole.
        if let Some(id) = shown {
            view(chat_id, vec![id]);
        }
    });
}

fn open_sponsored(message_id: i64) {
    let Some((chat_id, url)) = store::with(|store| {
        let chat_id = store.open?;
        let message = store.sponsored.get(&chat_id)?.iter().find(|message| message.message_id == message_id)?;
        Some((chat_id, message.sponsor.url.clone()))
    })
    .flatten() else {
        return;
    };
    let request = json!({
        "@type": "clickChatSponsoredMessage", "chat_id": chat_id, "message_id": message_id,
        "is_media_click": false, "from_fullscreen": false,
    });
    send(request, |answer| log_error("open a sponsored message", answer));
    crate::platform::open_link(&url);
}

/// Send `text` to the open chat, or with the strip above the composer: a reply, an edit, messages
/// to forward after it (actions.rs).
fn write(text: &str) {
    let text = text.trim();
    let Some(chat_id) = open_chat() else { return };
    // The message ends the typing; the next words say it again at once.
    TYPING.set(None);
    back_to_end(chat_id);
    // Slow mode holds us: the composer says for how long, and keeps the words.
    if admin::blocked(chat_id) {
        actions::set_draft(text);
        return;
    }
    if actions::send_with_bar(chat_id, text) || text.is_empty() {
        return;
    }
    send_text(chat_id, text, None);
}

/// What the user writes changed: the open chat sees that we are typing, or that we stopped when
/// the words are gone. Editing a message is no typing.
fn edited(words: &str) {
    let Some(chat_id) = open_chat() else { return };
    // "/…" alone: the bot's commands that start so are offered.
    bots::draft_changed(words);
    // The words stay with the chat (drafts.rs).
    drafts::changed(chat_id, words);
    if actions::editing(chat_id) {
        return;
    }
    let said = TYPING.get().and_then(|(chat, at)| (chat == chat_id).then(|| at.elapsed()));
    let Some(typing) = typing_now(!words.trim().is_empty(), said) else { return };
    TYPING.set(typing.then(|| (chat_id, Instant::now())));
    let action = if typing { json!({ "@type": "chatActionTyping" }) } else { json!({ "@type": "chatActionCancel" }) };
    let request = json!({ "@type": "sendChatAction", "chat_id": chat_id, "topic_id": null, "business_connection_id": "", "action": action });
    send(request, |answer| log_error("say that we are typing", answer));
}

/// What to tell a chat, `said` being how long ago it was last told that we are typing: that we are
/// (true), that we stopped (false), or nothing.
fn typing_now(has_words: bool, said: Option<Duration>) -> Option<bool> {
    if has_words {
        said.is_none_or(|said| said >= TYPING_SAID_EVERY).then_some(true)
    } else {
        // Only while the others may still see it.
        said.is_some_and(|said| said < store::TYPING_LASTS).then_some(false)
    }
}

/// Send `text` to a chat, as a reply to `reply_to` when given. The message shows itself as TDLib
/// sends it back (updateNewMessage), first as being sent.
pub fn send_text(chat_id: i64, text: &str, reply_to: Option<i64>) {
    let reply_to = reply_to.map(|message_id| {
        json!({ "@type": "inputMessageReplyToMessage", "message_id": message_id, "quote": null, "checklist_task_id": 0, "poll_option_id": "" })
    });
    let request = json!({
        "@type": "sendMessage", "chat_id": chat_id, "topic_id": topics::topic_json(chat_id), "reply_to": reply_to,
        "options": null, "reply_markup": null,
        "input_message_content": {
            "@type": "inputMessageText",
            "text": { "@type": "formattedText", "text": text, "entities": [] },
            "link_preview_options": null,
            "clear_draft": true,
        },
    });
    send(request, move |answer| sent(chat_id, answer));
    store::with(|store| store.dirty.scroll_to_end = true);
}

/// Telegram answered a message of ours: slow mode's wait starts (admin.rs), the draft is gone
/// (drafts.rs); a refusal (SLOWMODE_WAIT_N, FLOOD_WAIT_N, TOPIC_CLOSED, …) is shown by the
/// composer while the chat is in front.
pub(super) fn sent(chat_id: i64, answer: Result<serde_json::Value, Error>) {
    match answer {
        Ok(_) => {
            admin::message_sent(chat_id);
            drafts::sent(chat_id);
            if open_chat() == Some(chat_id) {
                super::with_ui(|ui| ui.global::<crate::Conversation>().set_send_error(slint::SharedString::new()));
            }
        }
        Err(Error::Stopped) => {}
        Err(Error::Telegram { message, .. }) => {
            eprintln!("telegram: cannot send a message: {message}");
            if let Some(seconds) = errors::wait_seconds(&message)
                && message.starts_with("SLOWMODE_WAIT")
            {
                admin::wait_refused(chat_id, seconds);
            }
            if open_chat() == Some(chat_id) {
                let words = errors::explain(&message);
                super::with_ui(|ui| ui.global::<crate::Conversation>().set_send_error(words.into()));
            }
        }
    }
}

/// Delete a message of ours that was not sent, or is still being sent: for us only, as it never
/// reached anyone.
fn delete_own(id: &str) {
    let (Ok(id), Some(chat_id)) = (id.parse::<i64>(), open_chat()) else { return };
    let request = json!({ "@type": "deleteMessages", "chat_id": chat_id, "message_ids": [id], "revoke": false });
    send(request, |answer| log_error("delete a message", answer));
}

/// A click on a message's file card: a downloaded file is shown in the Finder, one on its way down
/// is stopped, one on Telegram's servers is downloaded.
fn file_action(message_id: i64) {
    let Some(file) = store::with(|store| {
        let message = store.histories.get(&store.open?)?.messages.get(&message_id)?;
        match &message.content {
            api::MessageContent::Document { document, .. } => Some(document.document.clone()),
            _ => None,
        }
    })
    .flatten() else {
        return;
    };
    if let Some(path) = files::completed(&file) {
        crate::platform::reveal_file(&path);
    } else if file.local.is_downloading_active {
        let request = json!({ "@type": "cancelDownloadFile", "file_id": file.id, "only_if_pending": false });
        send(request, |answer| log_error("stop a download", answer));
    } else if !file.remote.is_uploading_active {
        files::download(&file, files::ON_SCREEN, |_| {});
        store::with(|store| store.dirty.conversation = true);
        store::refresh();
    }
}

/// Mute a chat for good, or unmute it.
pub fn toggle_mute(chat_id: i64) {
    let Some(settings) = store::with(|store| {
        let chat = store.chats.get(&chat_id)?;
        let mute_for = if store.muted(chat) { 0 } else { MUTE_FOREVER };
        Some(chat.notification_settings.with_mute_for(mute_for))
    })
    .flatten() else {
        return;
    };
    let request = json!({ "@type": "setChatNotificationSettings", "chat_id": chat_id, "notification_settings": settings });
    send(request, |answer| log_error("mute a chat", answer));
}

/// Unpin a chat wherever it is pinned, in All chats or in folders, or pin it in All chats: a
/// pinned chat is at the top of Workbench's tree whichever list it is pinned in.
pub fn toggle_pin(chat_id: i64) {
    let Some(pinned_in) = store::with(|store| store.chats.get(&chat_id).map(store::pinned_in)).flatten() else {
        return;
    };
    if pinned_in.is_empty() {
        pin(chat_id, ChatList::Main, true);
    }
    for list in pinned_in {
        pin(chat_id, list, false);
    }
}

/// Pin a chat in one list, or unpin it there: the lists of Broadsheet and Terminal, one folder at
/// a time.
pub fn toggle_pin_in(chat_id: i64, list: ChatList) {
    let Some(pinned) = store::with(|store| store.chats.get(&chat_id).map(|chat| store::position(chat, list).is_some_and(|position| position.is_pinned)))
        .flatten()
    else {
        return;
    };
    pin(chat_id, list, !pinned);
}

fn pin(chat_id: i64, list: ChatList, pinned: bool) {
    let request = json!({ "@type": "toggleChatIsPinned", "chat_list": list.to_json(), "chat_id": chat_id, "is_pinned": pinned });
    send(request, |answer| log_error("pin a chat", answer));
}

/// A link in a message or in its preview: a chat FinchGram opens itself (by its username, from an
/// @mention or t.me; a user), else the browser or the mail app. One whose words are not its
/// address (rich_text::HIDDEN) is asked about first, with the address shown (chats.rs).
pub(super) fn open_link(url: &str) {
    if let Some(address) = url.strip_prefix(super::rich_text::HIDDEN) {
        super::chats::ask_link(address);
        return;
    }
    let open_answer = |what: &'static str| {
        move |answer: Result<serde_json::Value, Error>| match answer {
            Ok(chat) => {
                if let Some(chat_id) = chat["id"].as_i64() {
                    open(chat_id);
                }
            }
            Err(err) => log_error(what, Err(err)),
        }
    };
    if let Some(username) = public_username(url) {
        send(json!({ "@type": "searchPublicChat", "username": username }), open_answer("open a chat by its username"));
    } else if let Some(user_id) = url.strip_prefix("tg://user?id=").and_then(|id| id.parse::<i64>().ok()) {
        open_user(user_id);
    } else {
        crate::platform::open_link(url);
    }
}

/// The username a link names: tg://resolve?domain=name, or t.me/name (a post's link, t.me/name/12,
/// names its channel). Other t.me links (invitations, sticker sets, …) are for the browser.
fn public_username(url: &str) -> Option<&str> {
    let name = if let Some(query) = url.strip_prefix("tg://resolve?domain=") {
        query.split('&').next()?
    } else {
        let path = ["https://t.me/", "http://t.me/", "https://telegram.me/", "http://telegram.me/"]
            .iter()
            .find_map(|site| url.strip_prefix(site))?;
        path.split(['/', '?', '#']).next()?
    };
    const NOT_NAMES: [&str; 12] = ["joinchat", "addstickers", "addemoji", "addlist", "share", "proxy", "socks", "iv", "login", "c", "s", "m"];
    let valid = name.len() >= 4
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !NOT_NAMES.contains(&name.to_ascii_lowercase().as_str());
    valid.then_some(name)
}

fn log_error(what: &str, answer: Result<serde_json::Value, Error>) {
    match answer {
        Ok(_) | Err(Error::Stopped) => {}
        Err(err) => eprintln!("telegram: cannot {what}: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_is_said_again_while_writing_and_taken_back_when_the_words_are_gone() {
        let seconds = Duration::from_secs;
        assert_eq!(typing_now(true, None), Some(true));
        assert_eq!(typing_now(true, Some(seconds(2))), None);
        assert_eq!(typing_now(true, Some(seconds(5))), Some(true));
        assert_eq!(typing_now(false, Some(seconds(2))), Some(false));
        assert_eq!(typing_now(false, Some(seconds(9))), None, "seen as stopped already");
        assert_eq!(typing_now(false, None), None);
    }

    #[test]
    fn links_that_name_a_chat() {
        assert_eq!(public_username("tg://resolve?domain=finchgram&start=hi"), Some("finchgram"));
        assert_eq!(public_username("https://t.me/finchgram"), Some("finchgram"));
        assert_eq!(public_username("https://t.me/durov/123"), Some("durov"));
        assert_eq!(public_username("https://t.me/joinchat/AbCdEf"), None);
        assert_eq!(public_username("https://t.me/+AbCdEf"), None);
        assert_eq!(public_username("https://example.org/finchgram"), None);
    }
}
