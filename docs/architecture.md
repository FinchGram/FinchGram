# Architecture: the app is a shell, TDLib does Telegram

[中文](architecture.zh-Hans.md)

Status: agreed direction (2026-09-29), after Coova Studio's architecture. The shell,
finchgram-tdlib and libmpv run on macOS; logging in, the chat list, text messages, photos and videos,
sending photos, videos and files, what can be done with a message (its menu: replying, editing,
copying, forwarding, reporting, deleting, choosing several) and notifications of new messages work,
in the design's three themes.
The decisions still open are listed at the end.

## Why

- A Telegram client is two things: the protocol with its local state (MTProto, encryption, the
  database of chats and messages, files, keeping in step with the servers), and the pages. TDLib,
  Telegram's own library, does the first completely. FinchGram's work is the second, and the media
  center.
- TDLib is C++. Kept in a program of its own, it stays out of the app's code: the app builds with
  plain `cargo build`, with no C++ toolchain and no foreign function interface, and a crash in TDLib
  does not take the window down.
- FinchGram runs on macOS first. Windows and Linux will follow; the rules below keep the door open.

## The idea

```
FinchGram (the shell: Rust + Slint)
│  pages · the app's state · settings · updates · notifications
│  talks to Telegram only through src/telegram/
▼
finchgram-tdlib   a separate program next to the executable, as ffmpeg is for Coova Studio:
                  TDLib (pinned) and a small host that passes TDLib's JSON over standard input
                  and output
```

## Terms

- **Shell**: the app itself: the pages, the app's state, settings, updates. It knows what a chat
  looks like and what the user can do with it, not how Telegram's protocol works.
- **finchgram-tdlib**: TDLib built from pinned sources by this repository's vendor build, with our
  host (`vendor/tdlib/host/main.cpp`). The only thing that talks to Telegram.
- **Adapter**: `src/telegram/`, the only code that talks to finchgram-tdlib.
- **Platform layer**: the few parts of the shell that differ from one OS to another: notifications,
  the tray, the dock badge, secure storage, opening links, showing files in the file manager,
  updates.

## Principles

1. The shell never speaks Telegram's protocol and never links TDLib. Everything goes through
   finchgram-tdlib and the adapter.
2. TDLib keeps its own JSON interface, as FFmpeg keeps its command line: requests, answers and
   updates are TDLib's objects exactly as its td_api.tl defines them, one per line. There is no
   protocol of our own on top.
3. One program runs one TDLib client, that is one account. The app runs one per account signed
   in, ten at most as in Telegram's own apps, each with a database folder and a key of its own
   (Several accounts, below). It ends when its standard input closes, after TDLib has closed and
   written its database out; after a log out it ends by itself.
4. A crash does not take the window down. When finchgram-tdlib ends unexpectedly, the requests still
   waiting fail and the adapter starts it again: TDLib's database is on disk, so it carries on. One
   that ends within 30 seconds of starting is broken, and the app says so instead of starting it
   over and over.
5. The version is part of the contract. `src/telegram/api.rs` is written against td_api.tl of one
   TDLib version, the one pinned in `vendor/tdlib/build.sh`. The adapter's first request asks
   finchgram-tdlib for its version; anything else is a packaging error. The types are written by
   hand, only for what FinchGram uses, and fields TDLib adds are ignored.
6. Files are passed by path. TDLib downloads into its files directory and reports the path; the
   shell reads from there. Nothing big crosses the pipe.
7. The development conventions hold ([conventions.md](conventions.md)): everything ships with the
   app, built from pinned sources by our own CI, and nothing is taken from the user's machine.
8. Platform code lives only in the platform layer. Everything else is shared Rust.
9. Telegram's terms for API clients are part of the design (core.telegram.org/api/terms): our own
   api_id; no "Telegram" in the name and not its logo; the app says that it uses the Telegram API;
   official sponsored messages in channels are shown; nothing interferes with read receipts, typing,
   online status or self-destructing messages; nothing obtained from Telegram trains or feeds AI.

## How the shell talks to finchgram-tdlib

- The program is looked for in one place only: next to the executable (`Contents/MacOS/` in the
  .app; `target/<profile>/` for `cargo run`, where build.rs copies it from `vendor/tdlib/bin/`).
  A release is signed by a team (scripts/sign.sh), the program with it, and starts the program
  only when it carries the same team's signature, unbroken (`src/telegram/process.rs`): it gets
  the key of the Telegram database, which the Keychain gives the app alone, and a program put in
  its place by something else on the machine would get it too. A FinchGram without a team's
  signature (`cargo run`, a bundle signed ad hoc) has nothing to hold it to, and starts it.
- Standard input: requests, one JSON object per line. Each carries an `"@extra"` number; TDLib
  copies it into the answer, which goes to the callback given with the request.
- Standard output: answers and updates, one per line. A reader thread parses them and wakes the UI
  thread only when its inbox was empty, so a burst of updates arrives as one batch. Updates nothing
  follows yet are dropped there. The inbox holds ten thousand at most: past that the reader waits
  for the UI thread to take them, and the program waits on its pipe in turn; a line over 64 MB,
  which nothing TDLib says comes near, is dropped.
- Standard error: TDLib's log (errors only, until the shell asks for more).
- `finchgram-tdlib --version` prints TDLib's version and commit; the vendor build checks it.

## Threads

- The UI thread runs Slint's event loop and owns the app's state: what TDLib has said about chats,
  users and messages, and the Slint models the pages show. The state changes there, from updates,
  in batches, with no locks.
- Each finchgram-tdlib has a writer thread and a reader thread.
- Work that takes time (decoding an image, reading a file) runs on a thread of its own and reports
  back through the event loop, as in Coova Studio. Images are decoded into a `SharedPixelBuffer` off
  the UI thread and become a `slint::Image` on it.
- There is no async runtime for the app's own work: TDLib does Telegram's networking. The one
  exception, since 2026-10-16, is the downloads engine's HTTP client (`src/downloads/http.rs`):
  hyper on a tokio runtime of its own, on two threads named "http", because HTTP/2 (which PikPak
  and the like need for speed: one connection whose streams keep it busy) only exists in Rust as
  async code. The engine blocks on that runtime from the transfer's own thread, so nothing outside
  `src/downloads/` is async, and the UI thread never touches it.
- The MCP server (`src/mcp/`) has a thread listening on its socket and one per connection. A
  connection's thread reads a line and answers it; a tool's work goes to the UI thread
  (`upgrade_in_event_loop`), where the store, TDLib and the page are, and its outcome comes back
  on a channel. So does the question whether a program may connect: the thread waits while the
  dialog asks the user.
- Voice input (`src/speech/`) has the microphone's tap, on one of the system's audio threads, which
  only hands the samples on, and a "voice" thread per dictation: a blocking WebSocket to the speech
  service the user chose (tungstenite over rustls; a read waits at most 20 ms, and the sound goes out
  between reads), or one upload at the end (ureq), then the request that tidies the words (ureq). A
  voice message transcribed by the user's own service has a "voice-message" thread, which has libmpv
  decode its file first. They report to the UI thread through the event loop; nothing of it is async.
- Music (`src/music/`, [music.md](music.md)) has a "music" thread that asks the user's server (the
  Subsonic API over ureq, blocking), one request at a time, a "music-covers" thread for the covers,
  which are many and slow, and a "music-fetch" thread per song on its way, which reads the song
  over HTTPS with Range requests into the cache while the music mpv reads the file through the
  `finchgram://` stream callbacks on a thread of mpv's own. All of them report through the event
  loop; nothing of it is async.
- Live streams (`src/telegram/live.rs`, [live-streams.md](live-streams.md)) have no thread of their
  own: each second of a stream is a TDLib request (getGroupCallStreamSegment), answered on the UI
  thread, where it is remuxed (`src/player/remux.rs`) and pushed into a pipe in memory
  (`src/player/pipe.rs`), which the live mpv reads through the `finchgram-live://` stream callbacks
  on a thread of mpv's own, waiting for bytes that have not come yet.
- A panic on the UI thread ends the app: Slint calls into the app through `extern "C"` functions,
  which no panic unwinds through, so Rust aborts there, and macOS's crash report shows abort() and
  nothing of the cause. The panic's message and place go into `panic.log` next to settings.toml
  first (`src/main.rs`), since the app started from the Dock has no terminal to print them to;
  docs/crash-reports.md has what is kept of a crash and how a report is read. The store
  (`store.rs`) is one RefCell: `store::with` inside `store::with` is such a panic, so a helper
  that needs the store while its caller holds it takes `&Store` (contacts::matching).

## The pages: three themes

The design has three themes: Workbench (the default), Broadsheet and Terminal. Each has a chat
window of its own (`ui/workbench/`, `ui/broadsheet/`, `ui/terminal/`); logging in, settings and the
profile are pages the three share (`ui/pages/`), in the theme's colours, type and shapes
(`ui/look.slint`).

- A theme is only pages. All three read the same globals (`ui/state.slint`, `ui/telegram.slint`)
  and call the same callbacks, which the same Rust code fills and answers. A feature is written once
  in Rust and drawn three times; the design's rule is Workbench first, then the other two, so that
  the themes stay in step.
- Switching is immediate (Settings → Appearance, or the View menu), with no restart: the window
  swaps its pages and nothing else changes, not even the open chat.
- Light or dark is each theme's own choice (`[appearance]` in settings.toml): Workbench and
  Broadsheet follow the system until told otherwise, Terminal starts dark. A theme switched to
  comes back as it was left.
- What the design shows but FinchGram does not have yet is greyed out, never left to look working.
- Terminal's command line (`ui/terminal/commands.slint`, CommandLine in `ui/terminal/terminal.slint`,
  `src/command_line.rs`; the design's 1b, "keyboard first, a / command line"): the line at the foot
  writes messages and runs commands, and it runs commands wherever the window is (the maintainer's
  word of 2026-11-14: in a terminal theme the commands must really work). With a chat that takes
  words in front it does both; with no chat in front, or while a group's topics are listed, it
  takes commands only and says so ("/ for commands"); in a chat one only reads (a channel, a closed
  topic) there is no input while it is read (no cursor under a channel, 2026-10-08). ⌘K, which is
  also the status bar's [⌘K cmd], asks for a command: the keyboard goes to the line with "/" on it
  (the design's openCmd), and in a chat one only reads the line comes for that one command. "/"
  lists above the line what can run where the window is: the commands of the chat's bot first
  (they go to the chat as they are), then the line's own, sifted by what is typed, a name typed
  in full first, ten rows in sight. ↑ ↓ pick a row, Tab completes its name, Return runs it (so "/se" is "/search" while that
  row is lit, whatever sends messages in Settings → General), Escape gives it up; words after a
  name go with it ("/search keeb", "/tools ai"). A "/word" that is nobody's command goes to the
  chat, as Telegram's apps send it. "/" typed into the toolbox's search is the line's too. The
  menus show a command beside the entry it stands for, as the other themes' menus show shortcuts.

## In the shell's code

- `src/telegram/`: the adapter. `process.rs` runs the program, `api.rs` has TDLib's types that we
  use, `mod.rs` sends requests, hands out answers, starts the program again and passes updates on.
  `store.rs` keeps what TDLib has said (chats, users, groups, folders, the messages of the open
  chats) and brings the pages' models up to date after each batch, touching only the rows that
  changed. The open chat's rows are its newest 100 messages, more as the view goes up: the pages
  lay every row out and measure it again at each change among them, so their number is what each
  new message costs. `login.rs`, `chats.rs`,
  `conversation.rs`, `actions.rs` (what can be done with a message), `bots.rs` (what bots put in a
  chat beyond messages, and the pinned message bar), `reactions.rs`, `topics.rs`, `drafts.rs`,
  `share.rs`, `admin.rs` (slow mode, below; `errors.rs` puts Telegram's refusals into the
  pages' words), `chat_info.rs` (the chat's info panel, below) and `info_pages.rs` (its pages), `manage.rs` (managing a group or
  channel, below), `account.rs` and
  `password.rs` (two-step verification) do what the pages ask for; `accounts.rs` lists the
  accounts signed in for the account menu, the toolbox and Broadsheet's rail and switches between
  them (Several accounts, below); `files.rs` downloads files,
  `avatars.rs` fetches the photos of chats and people for the rows that show them (a letter square
  until then, or for good when there is no photo), `viewer.rs` fills the media viewer and keeps its volume (the
  speaker's tray, ↑ ↓ and the wheel; `video_volume` and `video_muted` in settings.toml, for the next
  video and the next start), and `rich_text.rs` turns a message's formatted text (bold, links, …) into Slint's styled text.
- Notifications (`notifications.rs`, Settings → Notifications & sounds) are TDLib's: switched on
  with its `notification_group_count_max` option, TDLib decides what is worth one. It follows the
  chats' mutes and each kind of chat's setting (Telegram's own, for the account), waits a moment while
  another of the account's devices is in use, and takes a notification back once its message is
  read anywhere. The shell shows what TDLib adds (not what the user is looking at: the open chat
  while the window is in front) and takes back what TDLib removes; a click opens the chat.
- What Telegram's own apps let others see, FinchGram does too (the API terms): a message is read
  once it is seen (`conversation.rs`, viewMessages), the chat sees that the user is typing while
  they write (sendChatAction), and the account is online while the window is in front and in use
  (`online.rs`, TDLib's `online` option). Telegram goes by the last to hold back the notifications
  of the user's other devices, and TDLib to time FinchGram's. A photo or video sent to self-destruct
  (to be seen once, or for a time) is shown blurred until the user opens it in the media viewer,
  which tells TDLib (`viewer.rs`, openMessageContent); it then expires as Telegram's own apps let it.
  The viewer offers saving only where TDLib says the content may be saved (the chat may restrict it).
- Sending photos, videos and files (`attachments.rs`, the design's sixth round): the paperclip's
  menu opens the system's open panel; files dragged onto the window (`mod.rs`, winit's HoveredFile
  and DroppedFile, [drag-and-drop.md](drag-and-drop.md)) and pictures or files pasted with ⌘V come
  the same way. A card shows them before they go, with a caption and the choices Telegram's own
  apps give: as a photo or as a file, together as an album of up to ten, a self-destruct timer in a
  private chat, without sound. A picture goes as a photo and a video as a video only when its file
  is one Telegram takes as such (JPEG, PNG, WebP; MP4, M4V, MOV); anything else goes as a file, as it
  is. A video's length, size and still come from a libmpv of its own on another thread
  (`player/probe.rs`). The sending is TDLib's sendMessage and sendMessageAlbum; the messages show how
  far they have got from updateFile (`store.rs`), and a file, ours or theirs, as the design's card,
  which downloads it or shows it in the Finder. What may be sent follows the chat's permissions and
  ours in it (`store.rs`, send_rights). Caption length and file size follow Telegram's limits
  (TDLib's `message_caption_length_max` and `is_premium` options).
- The screenshot tool (`screenshot/`, the design's seventh round): the scissors in the composer,
  or ⌘⇧A (Settings → General → Screenshots, where the keys can be changed), hide the window if the
  setting says so (off by default), have the system take every display (`platform/`, macOS's own
  screencapture, once Screen Recording is allowed; a card says where to allow it), and cover each
  display with a borderless window of its own (`ui/shot.slint`) showing the frozen screen, dimmed
  all over. A drag makes a selection, which shows undimmed; a click takes the window under the
  pointer whole (the system's list of them, FinchGram's own among them unless it hid). The user
  adjusts the selection by its handles and the arrow keys, and draws on it: rectangle, ellipse,
  arrow, pen, text and mosaic, in three sizes and six colours, with undo. Rust owns the state and
  the annotations; the overlay only draws them and reports the pointer and the keys. Done draws
  the annotations into the picture with resvg (`screenshot/export.rs`, in the bundled fonts, the
  same in every theme) and opens the send card with it as "Send Screenshot"; Copy puts it on the
  clipboard; Save writes it to the Downloads folder, named as macOS names screenshots.
- A message's menu opens on a right click anywhere on the message. Its formatted words (Slint's
  StyledText) keep every click to themselves, so the right click is seen in the window's own events
  (`mod.rs`, through winit), counted in a global, and the row under the pointer asks for its menu.
  What the menu offers is what TDLib says can be done with the message (getMessageProperties).
- A chat's menu (a right click on it in the lists, `chats.rs`) mutes or pins it, copies its id
  (TDLib's chat id, the number bots and scripts know the chat by; the account's own is on the
  profile page), and puts it into one of the account's folders or takes it out. TDLib has no
  request for the last: the folder is fetched whole (getChatFolder), its chosen chats are changed
  and it is sent back (editChatFolder). A folder that takes chats by kind (contacts, groups, …)
  would keep a chat taken out, so there the chat is excluded by name as well. The menu also does
  what Telegram's own apps do with a chat: block or unblock a user (setMessageSenderBlockList),
  report the chat (reportChat, the steps a message's report goes through), leave a group or
  channel (leaveChat), delete a chat with a user or a bot (deleteChatHistory, for the other side
  too when TDLib says it can be); blocking, leaving and deleting ask first, and a chat left or
  deleted closes its tab.
  A folder's menu (a right click on its tab, or on its header in Workbench's tree) marks every
  chat of it as read: TDLib goes through the list (readChatList), and the read receipts are real.
  Two things TDLib leaves out are done after it (`finish_reading`, which "Mark as read" in the
  chat's info panel goes through as well). It does not read the topics of a group with topics,
  which Telegram counts apart from the group (tdlib/td#3782): `topics.rs` reads each, as
  Telegram's own apps do. And a chat that is read to its last message, but came from Telegram with
  a count, keeps that count in TDLib until a newer message is read: the lists, the Dock icon and
  the accounts' counts leave it out until then (`Store::settle_unread`).
  Its Sort by orders every folder's chats under the pinned ones, which keep Telegram's order: by
  the newest message (Telegram's own order), by name (as the UI language orders names: macOS's
  own comparison in that locale, so Chinese by pinyin and digits by their value,
  `platform::NameOrder`), or by unread messages (muted chats count as read, as their grey badges
  say). One choice for all folders, `chat_order` in settings.toml; `store.rs` sorts (chats_in).
- Saved Messages, the chat with oneself, is a fixed row above the chat list in the three themes,
  there before the account has used it: TDLib makes the chat (createPrivateChat) when the row is
  clicked. It is not repeated in the folders below, and the search over everything matches the
  names the lists show (Saved Messages, Deleted Account), not TDLib's titles.
- Searching in the open chat (`search.rs`: the header's magnifying glass, Terminal's "[search]",
  ⌘F) asks TDLib for the messages with the words (searchChatMessages, a hundred at a time, newest
  first; Telegram's servers answer, so the search is theirs, by whole words) and goes to them one
  by one, ⏎ up the chat and ⇧⏎ down, each lit up as a reply's original is. A match far above the
  messages loaded is not paged to: the page around it takes their place (`conversation.rs`,
  `History::has_newer`), older pages come as before and newer ones as the view comes down, until
  the chat's end; a message sent from there, or the chat opened again, starts from the end anew.
  A reply's original more than two pages up is reached the same way.
- The search over everything (`global_search.rs`, the design's compose.js round: the title bar's
  box, ⌘K, Terminal's /search) is a window over the chats. With nothing typed it shows the chats
  used last; with words, the chats here whose names have them and the contacts (`contacts.rs`:
  TDLib's getContacts, matched by name, username, or phone number when the words are one), then
  what Telegram's servers find after a pause: public users, groups and channels by username and
  title (searchPublicChats, less those joined and the contacts), a person by their whole phone
  number (searchUserByPhoneNumber, which finds only those who let others find them so; a number
  nobody has offers to add them as a contact), and messages (searchMessages). A public group or
  channel shows a card first, with its description (getSupergroupFullInfo), and joins from there
  (joinChat); a person opens as a chat (createPrivateChat), a message opens its chat at the
  message. ↑↓ choose, ⏎ opens, Esc closes.
- The pencil's menu (`new_chat.rs`; Terminal's /group, /channel, /dm, /contact): a new group takes
  its members, then its name and photo, and is a basic group with its members
  (createNewBasicGroupChat) or a supergroup without any or with more than a basic group holds
  (createNewSupergroupChat, the members added after); a new channel is made at its first step, as
  Telegram's own apps make it, so that the second can check and set its public link
  (checkChatUsername after Telegram's own rules, setSupergroupUsername) or show its invite link
  (the primary one, else replacePrimaryChatInviteLink, with a copy button), and the third invites
  subscribers (addChatMembers); a new chat is a contact's; a new contact is added by phone number
  (importContacts), a number with no account said so. A photo chosen (any picture macOS reads,
  `images::read`) goes up once the chat exists (setChatPhoto, cut square and made 640 pixels wide
  first). What Telegram refuses is shown in the
  dialog, which stays open; the service messages a new chat shows are the servers' own.
- Bots (`bots.rs`; no design yet, so the pages draw these plainly in their own colours): the
  buttons under a bot's message (replyMarkupInlineKeyboard) share their row's width under the
  bubble, and do what their kind says as Telegram's own apps do it. A callback asks the bot
  (getCallbackQueryAnswer; the button turns meanwhile) and shows its words as a notice, or as a
  dialog when the bot asks for one, or opens its link; a link (↗) asks first, with its site, as any
  link whose words are not its address does; a login button asks Telegram what the site wants
  (getLoginUrlInfo) and the user before logging in (getLoginUrl); a web app opens in the browser
  (openWebApp or getWebAppUrl for the address: FinchGram has no web view); switch-inline writes
  "@bot words" into this chat or one picked from the forward picker; copy copies; a user button
  opens their chat. The buttons follow the message's edits (updateMessageEdited carries the new
  markup) and go when it loses them. A bot's keyboard (replyMarkupShowKeyboard) sits above the
  composer, in a group as in a chat with the bot. Which message's keyboard a chat shows is TDLib's
  to say: the chat names it when it opens, and every change after comes with the message itself
  (updateChatReplyMarkup), a keyboard TDLib finds while the chat's messages load as well as one a
  bot sends now, or none when the bot takes it back. It is folded away with the keyboard button,
  or after one use when the bot asked for that (deleteChatReplyMarkup, after which TDLib hands it
  back as used and it stays folded at the next start too). Its keys send their words, in a group as
  a reply to the message the keyboard is on, as Telegram's own apps send them (a bot in a group is
  handed the replies to its messages, not everything said there), and between two when the
  keyboard asks for the reply; the one for the phone number asks first and sends a contact card, a
  location, a poll or a chat to choose are said to be beyond FinchGram yet, as paying is. "/"
  alone or "/words" in the composer (Terminal: on its command line, among its own commands) offers
  the commands of the chat's bot, or of the bots in the group (botInfo from getUserFullInfo, the
  groups' full info), and a bot's menu button stands left of the composer's tools: its web app, or
  its commands. A chat's newest pinned message (getChatPinnedMessage, asked again at
  updateMessageIsPinned) is a bar under the header that goes to it. A chat that protects its
  content (has_protected_content: no forwarding, no saving, and Telegram's apps keep it out of
  screenshots) is kept out of screen captures while it is in front: the window's sharing type is
  set to none (`platform::set_window_capturable`), so that screenshots and screen recordings show
  it blank, as macOS does for such windows.
- The design's fifth round (ui/extras.slint holds what the themes share: the chips, the picker,
  the round video message, the contact card, the topics, the share panel, and their words):
  - Reactions (`reactions.rs`): the reactions to a message are chips under it, ours lit; the
    smiley by the message opens a picker with what the chat allows, in Telegram's order for the
    message (getMessageAvailableReactions), and a double click gives the account's default
    reaction (updateDefaultReactionType). addMessageReaction and removeMessageReaction; TDLib keeps
    to how many one person may give here (chatAvailableReactions.max_reaction_count: one, three
    with Premium, fewer where the chat says), and the picker says so. A custom emoji reaction is
    drawn as the emoji it stands for (getCustomEmojiStickers, asked once), a paid one as a star.
    Channel posts take reactions too.
  - Topics (`topics.rs`): a group with topics (supergroup.is_forum) opens on its list of topics
    (getForumTopics): icon, name, last message, unread count, pinned, closed. A topic opened
    shows its messages alone (getForumTopicHistory; `History::topic_id` keeps messages of other
    topics out of the rows) with "All topics / the topic" under the header; what we send there
    goes with the topic (messageTopicForum). A closed topic takes no messages, and a line says so
    in place of the composer. A new topic takes a name and one of Telegram's icons
    (getForumTopicDefaultIcons, createForumTopic). updateForumTopicInfo and updateForumTopic are
    followed, and the row of a topic with a new message, or read further, is fetched whole
    (getForumTopic), since its unread count is not in the updates; not for every updateForumTopic,
    which TDLib sends with each topic it fetches as well. What is seen in a topic is told to Telegram for the topic
    (messageSourceForumTopicHistory) beside the chat: the one does not read the other. A topic's
    icon is its custom emoji's emoji, "#" for the general one.
  - Round video messages (messageVideoNote): a 180 px circle with the still, the play button and
    the length; a click plays it in place through the same player as the viewer (`viewer.rs`:
    the frame is Viewer.frame while Conversation.round-playing names the message), with the ring
    in the accent while it plays; TDLib is told it was watched (openMessageContent). Recording
    round video messages is not in FinchGram: there is no camera capture.
  - Voice messages (messageVoiceNote; `voice.rs`, from the design's round "秘密聊天与通话", B1
    and B2): the bubble has the play button, the waveform of 28 bars (TDLib's 5-bit waveform),
    which is also how far it has played and takes a click to go there, the time, a dot until it
    is listened to, the speed (1×, 1.5×, 2×) while it plays, and Transcribe, greyed; Terminal
    writes it as one line of block characters. It plays through an mpv of its own with no video
    (`src/player/audio.rs`), so that it and the media viewer never take each other's player;
    which one plays and how far is Conversation's, not the rows', so that the rows stay as they
    are while it plays; an incoming one tells TDLib it was listened to (openMessageContent) when
    it plays, as Telegram's apps do, and its sender sees that (updateMessageContentOpened marks it
    on every device). It stops at its end and when another chat comes to the front. A new one is
    recorded by holding the composer's microphone: letting go sends it, dragged left it cancels,
    dragged up it locks (then Delete, Stop and listen, Send); a click says to hold. The recording is
    AVAudioRecorder's, AAC in an M4A file in the caches folder (TDLib takes M4A voice notes, "audio/
    mp4"; no Opus encoder needed), sent as inputMessageVoiceNote with its length and its waveform
    from the loudness measured while it recorded; recordings older than a day are deleted at the
    start. The microphone not allowed shows the design's bar with the way to System Settings. Not
    built from the round: its first-press card before the system's question, and the mini player
    under the title bar for a voice message that plays out of sight.
  - Contact cards (messageContact; `contacts.rs`): who, their number, whether they are on
    Telegram; Message opens a chat with them (Invite, for someone not on Telegram, puts
    Telegram's invitation on the clipboard: a desktop sends no text messages), Add contact
    (addContact, or importContacts by the number), Share (the share panel).
  - Sharing (`share.rs`): a post's share link, or a card's Share, opens the panel: what is
    shared, a search over the chats we can write in (channels and groups with topics left out),
    several chosen at once, words of our own sent first, "Send to N chats". Posts and messages
    are forwarded (forwardMessages), a contact goes as a card (inputMessageContact). A chat that
    protects its content (has_protected_content) cannot be shared from, and the page says so;
    what Telegram refuses (CHAT_FORWARDS_RESTRICTED, FLOOD_WAIT_N) stays in the panel.
  - Drafts (`drafts.rs`): the composer is one; when another chat comes to the front, its words
    are saved for the chat that leaves (setChatDraftMessage) and the chat that comes puts its own
    back; writing saves after a pause too. updateChatDraftMessage brings what was written on
    another device. The chat list shows a draft in place of the last message, after the word
    "Draft" (Terminal's list: "✎").
  - The toolbox (`src/toolbox.rs`, ui/toolbox.slint, ui/<theme>/toolbox.slint; the design's
    seventh round, "百宝箱"): everything beyond the chats in one place. Workbench slides it out
    from the activity bar's logo over the list and the messages, a panel 780px wide under a scrim;
    Broadsheet from the rail's logo, 820px, set like a newspaper's index; Terminal has no drawer
    but puts the list in the pane's place under /tools (the command line and the status bar stay;
    "/tools 传输" or "/tools transfers" jumps to a category, the same command again or Esc closes,
    /accounts is the accounts category). ⌘J opens it in every theme (View → Toolbox). A search box
    at the top filters by name (⏎ opens the first tool found; Terminal's is a prompt line as its
    chat search is, no box and no rule under it, as tall as the command line, and "/" typed there
    is a command, which the command line takes), the categories stand at the left
    (All, then accounts, transfers, music, live streams, Jellyfin, Emby, messages, AI: the
    design's Media category was dissolved on 2026-10-31 at the maintainer's word, each of its
    tools a category of its own; in toolbox.rs a category is a row
    of one table and a tool a row of another), the sections at the right: the accounts as tiles
    (⌘1–⌘0; adding one), then every tool of each category with a line about it and what goes
    on: a card opens the tool and shuts the toolbox, and a tool that can be off (AI access, voice
    input) has its switch on the card, the same one its panel has. Pinning is a section of its own, the bar's
    (Activity bar, Rail or Status bar, the last category): a switch a tool, and the activity bar,
    the rail and Terminal's status bar show only the pinned tools, in the toolbox's order, one
    list for the three themes in `[toolbox] pinned` of settings.toml, nothing by default (the
    maintainer's word of 2026-10-24: the user pins what they want); the files on their way show
    as a number on a pinned Downloads button.
    Downloads is a family: the protocols a server can speak are listed under it (WebDAV, FTP,
    FTPS and SFTP, each with its default port and how many servers speak it); a protocol is a
    server's property, chosen when a server is added (docs/downloads.md), never a tool of its own.
    AI holds two tools, AI access and voice input, each a panel of the toolbox's own: its card, or
    its button on the bar, shows the configuration itself in the sections' place, with "‹ AI" back
    to the category's cards (ui/pages/ai-access.slint's AiPanel: the switch, the chats, the apps,
    the log; ui/pages/voice-input.slint's VoicePanel: the switch, then the key, the languages and
    the tidying). Neither is a section of Settings, which keeps FinchGram's own preferences (the
    maintainer's word of 2026-10-24 for AI access, and of 2026-10-26 for voice input: not
    Telegram's, so a tool). The tools the design draws
    but FinchGram does not have (Jellyfin, keyword hiding, scheduled messages) are
    listed faded and cannot be pinned; Live streams opens the chat window's own view of them
    (below), which has its place on the left already, and cannot be pinned either; so is Emby, which the maintainer added beside Jellyfin on
    2026-10-24, beyond the design's round (a media server page is still to be designed); Music
    (`src/music/`, [music.md](music.md)) is a page of its own, like Downloads. At the
    foot: the settings and the profile (the design's faded "AI settings" button left the same day,
    at the maintainer's word). Two of the maintainer's decisions of 2026-10-23 stand: the screenshot is not in the
    toolbox (its scissors stay under the composer, with their shortcut), and the gear stays off
    the bars (the settings are in the toolbox, the menu bar and ⌘,). The logo carries a dot while
    an unpinned tool has something going on (downloads on their way) or another account has unread
    messages (not in Broadsheet, whose rail shows them); a pinned tool's dot sits on its own icon.
  - The chat's info panel (`chat_info.rs`, the design's chat-info round): ⌘I, the header's sidebar
    icon (Terminal's "[chat info]") opens it beside the messages, squeezing them (the list yields
    down to 220px first), in every theme, and it stays open across chats and restarts
    (`chat_info_open` in settings.toml). It heads the chat with its picture, name and status, with
    the search in it and, for a bot the account owns (userTypeBot's can_be_edited), Change photo:
    the crop page of the management page below, by itself, then setBotProfilePhoto. Then come
    its facts (a user's phone, username and bio; a bot's or group's description; a public group's
    link; getUserFullInfo, getSupergroupFullInfo, getBasicGroupFullInfo), its settings
    (notifications, the mute's length, pin, the folders it is in, mark as read: viewMessages with
    force_read, auto-delete), the shared media (its three tabs with their counts,
    getChatMessageCount, and the newest nine photos and videos), a group's first five members
    (getSupergroupMembers; a click opens the chat with one), the invite link an administrator has
    (a click copies it), and the actions (block, report, clear history, leave, delete), which ask
    as the chat menu does (clear history: deleteChatHistory, the chat kept, "Also delete for" in a
    private chat). An owner or administrator has the Manage row, which opens the management page
    below. Only a private chat's Call is still greyed. The rows are built in Rust and drawn by each
    theme, so Terminal's keyboard walks them: ↑ ↓, ⏎, a row's letter, Esc.
  - The info panel's pages (`info_pages.rs`, the design's round 14, ui/chat-info-pages.slint), in
    the panel's place as the management page is, drawn once for the three themes in their
    ManageLook: the shared media in three tabs by month (searchChatMessages with the photo and
    video, document and URL filters, sixty at a time; a tile sends the chat to its message and
    the viewer shows it, a file downloads or shows in the Finder, a link opens), all members
    (getSupergroupMembers, Recent or Search on Telegram's servers; a basic group's from its full
    info, searched here), the administrators (getChatAdministrators; a group that hides its
    members shows a member these alone, saying why), auto-delete (setChatMessageAutoDeleteTime:
    off, a day, a week, a month; a group's or channel's needs the right to change its info, else
    the choices are faded with the reason), and the mute's length with what still notifies
    (setChatNotificationSettings: mute_for, disable_mention_notifications,
    disable_pinned_message_notifications).
  - Managing a group or channel (`manage.rs`, the design's "管理群组 / 频道" round, ChatManage):
    the Manage row swaps the info panel for the page, in the same column; Back or Esc gives the
    panel back. The page is drawn once for the three themes (ui/chat-manage-panel.slint), each
    handing it its tokens (ManageLook, in ui/<theme>/chat-info.slint), as the design's one markup
    takes a token set per theme. On it: the photo (a picture from the system's file panel, any
    kind macOS reads: HEIC, TIFF, GIF and the rest through ImageIO when the image crate cannot,
    turned the way it was taken by its EXIF orientation (`images::read`); cropped square on the
    crop page with a zoom and a drag, scaled to 640 pixels, setChatPhoto; the new photo shows at
    once, until Telegram's is here; a picture that cannot be read is said), the name
    and the description, saved together by the head's Save (setChatTitle, setChatDescription);
    public or private (checkChatUsername as the username is typed, after a pause, with three
    usernames to try when it is taken; setSupergroupUsername), and for a private chat the primary
    invite link (replacePrimaryChatInviteLink after a word) and further links with a name, an
    expiry and a limit (getChatInviteLinks, createChatInviteLink, revokeChatInviteLink); the
    members (getSupergroupMembers, or a basic group's full info; addChatMembers from the contacts,
    setChatMemberStatus banned after a word in the row, administrator with the design's first
    rights) and the administrators, each with a page of their rights and their title
    (chatAdministratorRights sent whole at every switch, the rights the page has no switch for
    among them, or they would be taken away; a title saved a moment after typing, as the
    administrator's tag in the group, setChatMemberTag, which is the member's and no part of the
    rights, and a group's only: a channel's page shows the field faded; dismissed back to a
    member); the group's settings (what members may do, setChatPermissions,
    folded into one line; slow mode, setChatSlowModeDelay; approving new members,
    toggleSupergroupJoinByRequest, with the requests waiting; topics, toggleSupergroupIsForum;
    and the fifth round's protected content, history for new members, hidden members and
    aggressive anti-spam) or the channel's (signatures, toggleSupergroupSignMessages; the
    discussion group among getSuitableDiscussionChats, setChatDiscussionGroup). What the user
    may not do is drawn faded with a lock (its tip names the right); what Telegram refuses is
    said at the top of the section it was asked in, with "Got it". A basic group becomes a
    supergroup (upgradeBasicGroupChatToSupergroupChat) when something only a supergroup has is
    asked of it, as Telegram's own apps do, and the conversation follows it into its new chat.
  - Slow mode (`admin.rs`): where a group has slow mode, the composer counts the wait down after
    a message (supergroupFullInfo.slow_mode_delay_expires_in, and SLOWMODE_WAIT_N when Telegram
    refuses one) and takes none until it is over; administrators are not held. (The design's
    fifth-round panel of rules and controls was replaced by the management page above; the rest
    of that panel, files, scheduled messages and per-chat privacy, is not in FinchGram yet.)
  - Not in this round: payments (a Buy button says so), polls, locations and choosing a chat for
    a bot; the mobile themes (FinchGram has no mobile app).
- The MCP server (`src/mcp/`, [mcp.md](mcp.md)): AI assistants' apps (Claude Desktop, Claude
  Code, …) read the user's chats and act in them through the running app, with the Model Context
  Protocol. The app listens on a Unix socket in its own folder; `finchgram mcp` (the same
  executable) is the stdio bridge an assistant's app runs. `protocol.rs` is JSON-RPC and MCP's
  methods, `tools.rs` the tools as the assistant sees them, and `src/telegram/tools.rs` what each
  does with the store and TDLib, on the UI thread, within what AI access (the toolbox's page) allows (off by
  default). `access.rs` is that page and the dialog that asks the user to allow an app the first
  time it connects (ui/ai-access.slint, ui/pages/ai-access.slint, in every theme): the switch,
  which chats, what an assistant may write, the apps allowed or turned away, the log. Reading
  marks nothing as read; secret chats, self-destructing media and the media of chats that
  restrict saving are never handed out.
- The Downloads page (`src/downloads/`, [downloads.md](downloads.md)): a WebDAV, FTP, FTPS or SFTP
  client for a NAS, a seedbox, PikPak, Alist/OpenList or a folder shared with `vget serve`, reading
  only until the user allows changes on a server (its form's switch), then deleting, moving,
  renaming and uploading there too. `webdav.rs`
  lists folders (PROPFIND), `transfer.rs` fetches a file in chunks of 8 MB over up to 12 connections
  into a `.part` file, going on from where it stopped, as vget does; `mod.rs` is the page's state on
  the UI thread, a "servers" thread for listings, one thread per file on its way, two at a time, and
  a "changes" thread per batch of changes.
  The servers with their passwords go into the app's database (below), the folder into settings.toml; a downloaded
  photo or video opens in the media viewer (`viewer.rs`, `view_file`). The page needs no account.
- Music (`src/music/`, [music.md](music.md); the maintainer's word of 2026-10-30, the canvas of
  2026-10-31): a music player, a tool of the toolbox of its own, whose sources are servers the user
  adds inside it that speak the Subsonic API (Navidrome, gonic, LMS, Ampache, Nextcloud Music,
  Koel), each a library looked at one at a time, never merged. `subsonic.rs` is the API client
  (token authentication, OpenSubsonic's extensions read where a server has them), `fetch.rs`
  brings a song over HTTPS into `~/Documents/FinchGram/music_cache/` while `src/player/music.rs`,
  an mpv of its own with gapless playback, reads it as it arrives through `src/player/stream.rs`;
  `mod.rs` is the page's state, the library, the queue and the player bar at the foot of every
  page. The sources with their passwords go into the database (`music_sources`), the volume and
  the order into settings.toml. The page needs no account.
- Live streams (`src/telegram/live.rs`, [live-streams.md](live-streams.md); the maintainer's word
  of 2026-11-07, the canvas "FinchGram Live"): Telegram's own, a fourth view on the left beside the
  chats, the channels and the bots, in every theme (Terminal: LIVE, `/live`), the list and the pane
  drawn once in ui/pages/live.slint. Who is live: the live stories of the story list
  (loadActiveStories, updateChatActiveStories, getStory) and the chats' video chats and live
  streams (a chat's video_chat, getGroupCall); the chat lists mark them, and a bar under a live
  chat's header opens it. FinchGram has no WebRTC: an RTMP stream is joined as a viewer with a
  payload that carries no media (as Telegram's web app joins one), then fetched a second at a
  time; each second is Telegram's header and a whole MP4 file, which `src/player/remux.rs` turns
  into one Matroska stream for an mpv of its own (`src/player/live.rs`, drawn into Live.frame as
  the viewer's is into Viewer.frame). Any other stream is listed for the phone and not joined. The
  comments are the group call's messages (free ones are sent here; paid ones are shown, and left
  to Telegram's own apps); the user's own stream opens as its host (viewers, Stars, top supporters,
  deleting comments, the end). Going live starts a live story (startLiveStory) or a channel's live
  stream (createVideoChat) as an RTMP stream and shows the address and key for OBS
  (getLiveStoryRtmpUrl, getVideoChatRtmpUrl). While the view is open it covers the open chat:
  what arrives there is not marked as seen until it closes, and closing it leaves the stream.
- Voice input (`src/speech/`, [voice-input.md](voice-input.md)): a tool of the toolbox's AI
  category, off until the user turns it on; the composer's sparkle while it is on (Terminal:
  `/voice`, which opens its panel while it is off).
  The user adds AI vendors (a name, an API format, an address, a key), any vendor, relay or
  server of their own that speaks one of the formats, and three features, each with its own switch,
  vendor and model chosen from lists (the vendor's own list of models), nothing chosen for the
  user: voice input, tidying its words, transcribing voice messages. `mod.rs` is a dictation's state
  on the UI thread (idle, listening, finishing, tidying, or failed with a reason), the strip's words,
  the words put into the composer at the end, the vendors, their models and their keys, and the
  toolbox's Voice input panel; `dictation.rs` is a dictation from the first sound to the words;
  `service.rs` the formats, the addresses, the model lists and the connections;
  `realtime.rs` OpenAI's and Qwen's realtime sessions, `doubao.rs` Doubao's binary protocol,
  `upload.rs` OpenAI's `/audio/transcriptions`, `tidy.rs` the tidying in three formats,
  `messages.rs` a voice message through the user's own service; `audio.rs` turns the microphone's
  sound into 16-bit PCM at the service's rate, band-limited. The microphone itself is the
  platform's (`src/platform/microphone.rs`, AVAudioEngine); the keys are credentials in the app's
  database (below), the rest is `[voice_input]` in settings.toml (a file of 0.7 becomes the first
  profile). Transcribe under a voice message is `src/telegram/voice.rs`: Telegram's own
  transcription first, the user's own service when they allow it.
- `src/player/`: video through libmpv, drawn into the window (the media viewer's player); voice
  messages through an mpv of their own with no video (`audio.rs`).
- `src/platform/`: the platform layer. So far: what the account's list of sessions calls this
  device, the transparent title bar on macOS, opening links, the clipboard (words and pictures);
  and on macOS (Settings → General)
  staying in the Dock when the window is closed, as the design's "When closing the window: Minimize
  to tray" has it (the Dock icon shows the window again, and Quit lets TDLib close first), the icon
  in the menu bar, and launching at login (SMAppService, macOS 13 and later); notifications through
  the system's UserNotifications framework (only for the app as a bundle, so not from `cargo run`),
  the unread count on the Dock icon, and its bounce (Settings → Notifications & sounds); the folder
  chooser for the Downloads page, the Keychain, where the keys of the two databases are, and the
  microphone with the question whether FinchGram may use it: AVAudioEngine's tap for voice input,
  AVAudioRecorder for voice messages (`microphone.rs`); the open panel for one picture of any kind,
  and ImageIO for the pictures the image crate cannot read (HEIC, TIFF, GIF, AVIF, …), turned the
  way they were taken; and a video frame's way from mpv to the window (`video.rs`): an OpenGL
  context of mpv's own, and an IOSurface that mpv draws into and Metal reads ([skia.md](skia.md)).
- `src/update.rs`: the self-updater ([conventions.md](conventions.md), section 3).
- `src/settings.rs`, `src/i18n.rs`, `src/fonts.rs` (the UI fonts, compiled into the executable).
- `src/images.rs`: pictures (photos, video stills, the photos of chats and people, the tiny previews
  in messages), decoded off the UI thread, and a cache of them; a photo turned by its EXIF
  orientation, and what the image crate cannot read read by the platform (`read`). A picture
  whose header promises more than 256 MiB of pixels is not decoded by either, since a few bytes
  of header can ask for gigabytes.
- `src/screenshots.rs`: every page in every theme, light and dark, drawn to a PNG with made-up data
  by Slint's software renderer (`cargo test screenshots -- --ignored`).
- `src/player/frames.rs`: two small videos of known colours played by the app's own player in the
  app's own window, drawn by Skia over Metal into a texture and read back: the colours, which way
  up, every frame in its order (`cargo test video_frames -- --ignored`).
- `src/telegram/timing.rs`: how long the pages take to follow the store, with many made-up chats and
  messages, drawn the same way (`cargo test --release refresh_timing -- --ignored --nocapture`).
- `ui/`: `app.slint` (the window: its menus and which page shows), `state.slint` and
  `telegram.slint` and `downloads.slint` (the globals Rust and the pages share), `look.slint`, `format.slint` (dates,
  counts and kinds of message in the UI language), `widgets.slint` and `chat.slint` (shared parts),
  `viewer.slint` (the media viewer, over the whole window), `voice.slint` (voice input's state and
  words), `pages/`, and the three themes' folders.
- `crates/finchgram-ui/`: the UI as a package of its own. Its build.rs compiles `ui/app.slint` with
  the translations of `lang/` bundled in, and the app uses the windows, globals and types it makes
  as its own (`use finchgram_ui::*` in `src/main.rs`; docs/conventions.md says why).

## Several accounts

Up to ten accounts are signed in at once (`src/telegram/mod.rs`, `accounts.rs`), as in Telegram's
own apps. Each has a finchgram-tdlib of its own, running all the time, so that every account's
messages arrive and notify; one account is in front, the one the pages show, and the others keep
their chats, tabs and drafts for when they come back.

- **Slots.** An account's place on disk is its slot, 1 … 10: slot 1 has `tdlib` and
  `media_cache`, slot 2 has `tdlib-2` and `media_cache-2`, and so on, each with a key in the
  Keychain named like its database folder ("tdlib", "tdlib-2"). The number is a place, not the
  account's turn in the list: an account keeps its slot for as long as it is logged in, whichever
  accounts come and go beside it. At the start every slot that has a folder is started; the
  account in front is the one that was when the app last ran (`account` in settings.toml). "Add
  account" takes the first free slot and shows the login page for it; an account left before
  logging in is dropped, and a slot found empty at the start while other accounts are there goes
  too.
- **A slot's folders are one account's.** At a log out TDLib destroys its database and nothing
  else (seen with 1.8.67 run without a network: `db.sqlite` and `td.binlog` go, every other file
  stays): the photos, videos and files it downloaded are still in the media folder, the profile
  photos, thumbnails and stickers in folders beside the database. Left there, they would lie
  among the files of the account that logs in next in the slot, until someone cleared them by
  hand. So once TDLib has closed, the app removes both folders (`remove_folders`): with other
  accounts there the slot goes with them; the only account's slot stays, and a fresh
  finchgram-tdlib starts in it for the next login, which downloads again what it looks at. (Until
  0.9.2 the only account's folders stayed as they were. What such a log out left is not looked
  for: the user clears the folder.) Nothing else removes a folder. An account that failed (its
  database's key gone from the Keychain) keeps both; they are the user's to remove, as the app
  then says. A media folder whose database folder is gone (removed by hand then, say) stays for
  the account that logs in there next: most often the same one, and TDLib takes a file that is
  there for one it is asked for when name and size are the same and Telegram's hashes of it
  agree. The app does not remove it on a guess of its own that no account uses it: where iCloud
  keeps Documents in step between two Macs, it may be the cache of an account logged in on the
  other.
- **Context.** Which account a piece of code means is a matter of context (`telegram::context`):
  while a batch from one account's finchgram-tdlib is handled, `send` and `store::with` are that
  account's; at any other time (a click, a timer) they are the account in front's. Work an account
  does later on its own (a timer it set, a photo decoded off the UI thread) keeps its account with
  `in_context`. The pages follow only the account in front: `store::refresh` does nothing for
  another account, whose store keeps its dirty flags until it comes to the front, when its models
  are given to the pages and everything is built again. What is per account beyond the store
  (which chat lists are loaded, the contacts, the downloads waited for, the unread count, where
  the login is) is keyed by the slot, or kept with the account in `mod.rs`.
- **Switching.** A click on an account in the account menu, the toolbox or Broadsheet's rail;
  ⌘1 … ⌘0 (the Account menu; in Terminal ⌃1 … ⌃0 too, as its pane says); or a click on another
  account's notification. The account leaving keeps the composer's words with its chat
  (`drafts.rs`), closes its menus, dialogs and the viewer, and goes offline; the one arriving
  shows its store, its login step when it has no account yet, and is online while the window is
  in use.
- **Notifications and the Dock.** Every account notifies. A notification's name begins with the
  account's slot, and a click brings that account to the front, with the chat. The Dock's number
  is every account's unread messages added up; the logo of the activity bar and of the rail
  carries a dot while an account not in front has unread messages.
- **AI access.** The MCP server's settings ([mcp.md](mcp.md)) are one account's: the first that
  signed in, and that one as long as it is signed in here, whichever account is in front;
  assistants work with that account. Once it is gone (logged out), the account in front takes its
  place, and the apps allowed ask again, as they do when another account logs in with one account.
- **Not yet.** A window per account.

## The app's database

What FinchGram keeps that is neither a preference nor Telegram's goes into a database of its own:
`finchgram.db` next to settings.toml (`src/database.rs`), a plain SQLite file that any SQLite tool
opens, since the user's data is the user's (the maintainer's word of 2026-10-24; up to 0.5.9 the
file was encrypted as a whole with SQLCipher). Only the password column is sealed (and a
credential's value, below), with AES-256-GCM
under a random key made the first time and kept in the Keychain under "FinchGram" (the account
"database"), where only this app reads it, and sealed to the server it is for (its protocol,
address, port and account are the seal's additional data, so that the sealed text does not open in
a row naming another server); the app shows a password in the server's form, so the user can read
it there. The rows of the programs allowed at AI access carry a tag under the same key, over the
program, the answer and the Telegram account it was given for, so that a row written by anything
but FinchGram, changed since, or kept from another account's time, is not believed; so do the SSH
servers' keys, and the AI access settings in settings.toml (`settings::Mcp::seal`, checked at the
start by src/mcp/access.rs). TDLib's database has a key of its own kept the same way (the account
"tdlib"), since 0.4.18. The rule: preferences go into settings.toml, which stays small and
readable by hand; records go into the database; Telegram's own state is TDLib's. Today the
database holds the servers of the downloads page with their passwords and whether the user
allows changes on each (docs/downloads.md), the
programs allowed or turned away at AI access (docs/mcp.md), the keys of the SSH servers the
user trusted, with the day (docs/downloads.md), and the app's own credentials that are no server's:
voice input's keys, one for each AI vendor (`voice_input.connection.<id>`, docs/voice-input.md),
each sealed to its name and to the vendor's API format and address as settings.toml has them, so
that a vendor pointed at another address by anything but FinchGram's own dialog has no key until
the user types it again;
what comes after (a download queue that outlives a restart, logs, per-chat settings) gets a table
when it is built.

Since 0.6.0 the layout is numbered: SQLite's own `PRAGMA user_version` holds `LAYOUT`, counted up
with every change to a table, each with its step in `database::upgrade`. A file from an older
FinchGram is first copied as it is into `~/Documents/FinchGram/backup/` (the passwords stay
sealed in the copy), then brought up step by step, each step one transaction, automatically and
without a dialog; a file from a newer FinchGram is refused with a message, so that the newer
layout stays as it is. Steps add columns with defaults wherever they can, so that an older
FinchGram still opens a newer file. The file of 0.5.9 and before is not read: it is moved into
that backup folder and a new file made, at the maintainer's word (the app had six stars that day).
Layout 2 (after 0.6.2) sealed the passwords to their servers, gave the programs' rows their tag
(the rows of before were dropped, since nothing vouched for them, so every program asked again
once) and the SSH servers' keys the day they were trusted. Layout 3 (after 0.6.3) gave the SSH
servers' keys a tag of their own; the rows of before were dropped, so every SFTP server shows its
key once more. Layout 4 gave the servers `allow_changes`, off for every server of before; layout 5
added `credentials`, the app's own secrets by name (both after 0.6.3). Layout 6 (after 0.7.5)
sealed a credential to its vendor's format and address as well as its name (the keys of before
are sealed again that way by voice input at that first start, the only time they still open) and
tagged the programs' rows for the account they were allowed for; the rows of before named none
and were dropped, so every program asks again once. Layout 7 (after 0.7.6) added `mcp_apps.identity`,
the cdhash a program without a team's signature is held to besides its path, in the row's tag;
the rows of before were dropped once more. Layout 8 (after 0.7.7) added `music_sources`, the
music page's servers, each password sealed to its source. Layout 9 (after 0.7.10) added
`live_follows`. Layout 10 (after 0.8.0) gave the servers' rows a tag, over the server and whether
the user allows changes on it: `allow_changes` is believed only with it, so that a program that
can write the file cannot turn it on; the rows of before were tagged as they were.
Settings keys are never renamed without a serde alias, and the Keychain items keep their names.

## Platforms

| | macOS | Windows | Linux |
|---|---|---|---|
| When | now | planned | later |
| finchgram-tdlib | built by our CI (Apple silicon) | planned | planned |
| Updates | our updater | our updater | our updater or packages |

## Not now

- **Calls.** TDLib only does the signalling; the media part (tgcalls) is a large project of its own.
- **Plugins by other people.** They first need a trust model: who signs them, what the user
  approves, how they are sandboxed.
- **Voice input beyond the user's own key.** The first of the five steps of
  [voice-input.md](voice-input.md) is built (2026-10-25), open to any vendor and to servers the user
  runs since 2026-10-26; the others are not: a plan sold by FinchGram, the operating systems' own
  recognizers, and a router between them (today the user picks the main language).
- **A livelier bird in the menu bar.** Planned on 2026-11-04 for a day the maintainer feels like
  it ([menu-bar-icon.md](menu-bar-icon.md)): a dot on the menu bar's mark while there are unread
  messages, and a hop when a message comes, under "Flash taskbar"; today the icon is a still
  template image with a menu.
- **More live streams.** The first version is built (2026-11-07, [live-streams.md](live-streams.md)):
  Telegram's own, RTMP streams only. Not yet: the streams Telegram switches to stream mode for a
  large audience (their sound and pictures come apart), sending paid comments, streams the user
  brings over HLS, and going live from the Mac's own camera or screen. No peer-to-peer and no relay
  of our own: for one broadcaster and many viewers the relay is the architecture, and Telegram runs it.

## Open questions

1. **Database encryption**: settled in 0.4.18. TDLib's database and the app's own are encrypted
   with random keys kept in the Keychain (The app's database, above).
2. **Where downloaded files go**: settled on 2026-10-20: `~/Documents/FinchGram/media_cache`, where
   the user can see the folder and clear it (what is cleared is fetched again when looked at); no
   size limit, by the maintainer's choice. The folder is its account's and goes when the account
   logs out (2026-12-04; Several accounts, above). What is fetched when, how a video plays while it
   downloads (since 2026-10-29), and what is to come (fetching ahead), is in
   [media-files.md](media-files.md).
3. **Media playback** (the media center): voice messages (any format mpv reads), video, GIFs and animated stickers
   (WebM, Lottie). Decided on 2026-09-30: mpv. It comes as libmpv, built from pinned sources by
   `vendor/mpv/build.sh` as finchgram-tdlib is: mpv with FFmpeg, libplacebo and libass (FreeType,
   FriBidi, HarfBuzz), all static in one library that depends only on macOS; the app links it and
   carries it in its bundle's Frameworks folder. mpv decodes with VideoToolbox where it can, and draws
   with OpenGL, the one way libmpv has of drawing on the GPU: in a context of its own with no window,
   into a surface the window reads as a texture (an IOSurface on macOS, `src/platform/video.rs`). Each
   time the window is about to render, the player has mpv draw its newest frame (`src/player/`,
   [skia.md](skia.md)), and the media viewer shows the texture. The price: libmpv decodes inside the app's
   process, so a crafted video that breaks a decoder takes the window with it. FFmpeg is
   built without encoders or devices, and follows upstream; should that not be enough, playback
   moves into a sandboxed helper process that hands its picture over (IOSurface on macOS). Since
   mpv-0.41.0-2 (2026-11-08) it has network code for the Live view's streams (the canvas "FinchGram
   Desktop 直播", round 12): HTTP, HTTPS through mbedTLS (the Keychain's roots handed to it as a
   file), HLS, DASH through libxml2, RTSP; only the Live view's players may reach it, and they
   check every certificate (`tls-verify`, which mpv leaves off by default; without the roots an
   HTTPS stream does not play, rather than play unchecked). Every other player opens the file it is
   given and nothing that file names (`LOCAL_ONLY`, `src/player/mod.rs`): FFmpeg's protocols are
   held to files, mpv follows no reference (playlists, edit lists, cue sheets, a Matroska file's
   other segments) and loads no file beside it, so that a Telegram file that is a list of other
   files or addresses inside, whatever its name says, has nothing fetched and nothing else played.
   The decoder that hands a voice message's sound to the user's AI vendor (`src/player/decode.rs`)
   takes sound files of a few kinds only besides, since what it decodes leaves the Mac (the
   security review of 2026-11-13). Music keeps it that way:
   songs from the user's own server come through the app's HTTP client into a cache file, which an
   mpv of the music's own reads as it arrives ([music.md](music.md)).
   Lottie stickers need something else (rlottie), and WebM stickers a VP9 decoder that keeps their
   transparency (libvpx; FFmpeg's own leaves it out). Until then a moving sticker shows its still
   thumbnail; still stickers show as they are.
4. **Rendering**: Slint's Skia renderer, over Metal on macOS, since 2026-11-11 (FemtoVG over OpenGL
   before; [skia.md](skia.md) has the move, what was measured before it, and what stays of OpenGL:
   mpv's own drawing). The design's typefaces are bundled,
   with Noto Sans SC, JP, KR and Arabic for the UI's Chinese, Japanese, Korean and Arabic
   (Workbench and Terminal draw Chinese with the system's PingFang before Noto Sans SC, as their
   design's font stacks do; Broadsheet's design names Noto Sans SC alone), and Noto
   Sans Math and Symbols 2 for the symbol blocks no script owns, which the text layout never looks
   up in the system's fonts (the UI
   language's own first among the fallbacks, `fonts.rs`); emoji come from the system's colour
   emoji font, which `fonts.rs` puts right after the body font so that the CJK fonts' black-and-
   white emoji do not win (a font that has its own glyph for a heart or an arrow still draws it, as
   Source Sans 3 does ❤); other scripts in messages come from the system's fonts. Skia is built
   from source by our own CI (`vendor/skia/build.sh`): its Rust bindings would download a prebuilt
   library by default, which conventions.md does not allow. What stays of tiny-skia and resvg, and
   what of our own Skia could draw later, is in [skia.md](skia.md) too.
