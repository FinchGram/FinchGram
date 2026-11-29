# Downloads: a WebDAV client in the media center

[中文](downloads.zh-Hans.md)

Status: built on 2026-10-16 from the design's round for it ("FinchGram Desktop 下载"), in every
theme; released in v0.4.0. FTP, FTPS and SFTP since 0.6.0; the SSH key dialog (the eighth round)
in 0.6.3; changes on the server (the ninth round, below) built on 2026-10-24, after 0.6.3.

## What it is

A page where files come from servers over WebDAV, FTP, FTPS or SFTP: a NAS (Synology, QNAP), a
seedbox, PikPak, Alist or OpenList (which put cloud drives behind WebDAV), Nextcloud, `rclone serve
webdav`, or a folder shared with `vget serve`. The user adds a server, browses it in the app, picks files or whole folders, and
they arrive in the downloads folder over several connections at once, the way the maintainer's
command-line tool vget fetches them. Photos and videos open in the media viewer when they arrive.

FinchGram changes nothing on a server unless the user allows it for that server (the switch in
the server's form, off for every server until they turn it on). Then it can delete, move, rename
and upload there, each on the user's own click, with a dialog before anything is deleted
(Changes on the server, below). It is not a sync client: the user picks what comes, and what goes.

## The page

View → Downloads (⌥⌘L); the toolbox's Downloads (⌘J, docs/architecture.md), pinned to Workbench's
activity bar and Broadsheet's rail by default, the button carrying the number of files on their
way; and "[↓ 2 downloading]" in Terminal's status bar. The page needs no Telegram account: it opens
before logging in.

Three columns:

- **Servers**, on the left: each with its name, a badge with the protocol it speaks, its host and
  its status, checked when the page opens: Connected,
  Password rejected, Not reachable. A right click gives Edit, Remove and Copy address. Add server
  is the last row. Its form asks for the protocol first (WebDAV, FTP, FTPS or SFTP, see below),
  then the name, the address with the port beside it (the protocol's default stands in the empty
  field: 80 or 443 for WebDAV, 21, 990, 22; a port typed in the address goes into the field), the
  account, and for SFTP how to sign in, with a password, the key waiting for another version.
- **The folder**, in the middle: where we are as a path, "Home NAS /Movies/2026", each folder of it
  a step back, then the folder's name, a box
  that filters the listing by name, a refresh button, Upload where the server takes changes, and the
  "Transfers" button that shows or hides the queue, with the number of files on their way. The
  listing is a table: a checkbox for each
  file, an icon by kind, the name, when it was modified, its size; folders first, then names in the
  order of the UI language. A folder opens on a click. Chosen files are counted at the foot with
  their size: Clear, Download, and Open when the one chosen file is a photo or video; Move… and
  Delete where the server takes changes. A right click
  on a file gives Download, Open and Copy link; on a folder, Open, Download folder and Copy link; on
  one of several chosen files, Download N items; and, where the server takes changes, Rename, Move
  to… and Delete… under a line.
- **Transfers**, on the right, 380 px: the queue, downloads and uploads together, each with an
  arrow on its icon saying which way (uploads in a colour of their own: teal, green, amber by
  theme). Each file has its name, a progress bar, "4.1 GB
  of 10.8 GB · 24.3 MB/s · 5 min left" (an upload: "To 2024 · 980 MB of 2.8 GB · …"), and an X that
  stops it. A stopped file says why and how
  much is kept, with Retry; a finished download has Show in Finder, a finished upload Show, which
  goes to its folder on the server with the file chosen. A right click gives Cancel, Retry,
  Show in Finder and Remove from list; once a file is done, Clear finished stands at the head beside
  Hide and takes every finished file off the list at once. Under the heading, "2 active", or "1 down
  · 1 up" when both kinds are on their way. The foot says how many connections a file gets and where
  downloads go, with Change, which opens the folder chooser. Hide folds the column; the choice is
  remembered, and the column comes out by itself when a transfer starts. With nothing in the queue
  the column is not there at all.

Open fetches the photo or video and then shows it in the media viewer, the same one as for
Telegram's media, with the player's speed and volume. Any other file is shown in the Finder when
it arrives. Download folder lists the folder's tree first, eight folders at a time with the total
growing on the page as files are found, then fetches the files into the same tree under the
downloads folder, six at a time (a server that takes half a second per request would otherwise
make a folder of small files crawl), the files sharing the transfer's streams, first requests
included, so that a folder never has more requests out than one file would; a file already there
with the same size is skipped.

## Changes on the server

The design's ninth round ("写操作 · 删除 移动 重命名 上传", 2026-10-24). Everything in it hangs on
one switch in the server's form, "Allow changes to files on this server", below the password: off
for every server, including the ones added before this round, until the user turns it on (the
`allow_changes` column of the `servers` table, layout 4, believed only with the row's tag, layout
10: a program that can write the file cannot turn it on). With it off, the page is the read-only
client it was: no Upload, no Move…, no Delete, no write items in the menu. With it on, on a server
that is reached:

- **Rename**, in the menu of one entry (greyed when several are chosen): the row becomes a field
  with the name, all of it but the extension selected. ⏎ keeps it, Esc lets it go, a click
  anywhere else keeps it too (a bad name is let go then). A name taken in the folder, or with a "/"
  in it, is said in red under the field and not sent.
- **Move to…**, in the menu or at the foot: a dialog over the page with the server's folders only,
  opened at the folder above the one looked at, each folder a step in with a click, the way there
  as crumbs, "Current folder" beside the one the items are in, a folder that is itself moving (or
  under one) greyed with "Can't move a folder into itself". New folder types a name at the top of
  the list and makes it on the server (⏎), then goes into it. Move here (⏎) is faded in the folder
  the items are in; it moves within the one server only.
- **Delete…**, in the menu or at the foot, in red: a dialog first, naming the first four items with
  their sizes (a folder with what it holds, counted by listing it, "Folder · 12 items inside"), "and
  N more", the word that there is no trash on the server, and that folders go with everything in
  them. The Delete button is filled red; ⏎ does nothing here, deleting takes a click; Esc cancels.
  Done, a toast at the foot says "Deleted 3 items".
- **Upload**, in the toolbar (the open panel, several files at once) or by dropping files from the
  Finder on the window while this page is in front: a dashed box over the folder says "Drop to
  upload to 2024" with the way there, or, on a server that said it only reads, "The server doesn't
  allow changes". Each file joins the queue as an upload into the folder looked at, over one
  stream, from its first byte: no upload goes on where it stopped, "Stopped: … Retry starts over".
  A folder dropped is left where it is (files only, this version). A finished upload lists the
  folder again when it is the one looked at.
- **The same name at the destination**, of a move or an upload, asks before anything moves: "“x” is
  already in 2024" (or "3 items are already in 2024", the first four listed), "The other 2 move as
  usual", and three answers: Replace (an outline in red: it deletes what is there; folders are
  not merged), Skip, and Keep both (⏎), which adds "(2)" to the new one's name, "(3)" when that is
  taken too. Esc cancels the whole move or upload.
- **What the server would not do** is said under the folder's title, in red with an X to dismiss
  it: "The server refused to delete “x” (403 Forbidden)", in the server's own words (an FTP reply
  such as "550 Delete operation failed.", SFTP's "Permission denied"); a change that failed for
  another reason, "Couldn't delete “x”: Cannot reach nas.home". An upload the server refused says so
  in its row, in red, with Retry. A batch (several files deleted or moved) stops at the first
  refusal, and the folder is listed again, so what was done shows.
- **A server that only reads.** A WebDAV server is asked, with OPTIONS, which methods it allows:
  one whose Allow header names none of DELETE, MOVE, PUT and MKCOL said it only reads (PikPak with
  its read-only switch on), and the page greys the write items, with "The server doesn't allow
  changes." under them, Upload with them, and the drop box says so; the form notes "This server said
  it only allows reading." under the switch. A server that allows them, or says nothing (no Allow
  header, FTP and SFTP always), is tried, and refuses or not. Test connection adds a line under its
  result: "Changes: allowed by the server." / "the server only allows reading." / "the server didn't
  say. You'll know when you try."

On the wire: WebDAV's DELETE (deep on a collection), MOVE with a Destination on the same server
and `Overwrite: F` unless Replace was chosen, MKCOL, and PUT with the file streamed as the body and
its Content-Length from the start (a server that refuses chunked uploads, nginx's dav module with
its 411, takes it); a redirect that keeps the method is followed with the file read again, under
the client's rules for the credentials and for https. FTP: DELE, RMD, RNFR and RNTO, MKD, STOR;
SFTP: remove, rmdir, rename, mkdir, and a file created and written. Neither FTP nor SFTP deletes a
folder in one go, so a folder is walked first, each folder listed once (at most 100,000 of them, 64
deep, as a folder download), its files deleted as they are met, the folders removed from the
deepest up; a name in a listing that is not a name stops it. Every change runs on a thread of its
own ("changes"), one batch at a time, apart from the "servers" thread that lists; an upload is a
transfer like a download, two at a time with them. Nothing is written to a server from anywhere
but a click on this page.

## How a file comes

The engine, `src/downloads/transfer.rs`, began as vget's and keeps its numbers: twelve streams,
chunks of 8 MB, the `.part.json`. Since 2026-11-28 it asks differently (step 3; vget asks the
server for every chunk):

1. The first request asks for the first chunk, `Range: bytes=0-8388607` (or the first chunk still
   missing of a stopped download). A 206 answer gives the file's size and says the server does
   ranges, and its body is that chunk, streamed in while the other streams start on the rest; a
   200 answer means the server does no ranges, and its body is the whole file. One round trip
   per file, where a probe for two bytes used to cost a second more on PikPak. Every 206, this one
   and the chunks', must say in its Content-Range that it carries the bytes asked for, with a body
   of that length and the size the first answer gave; an answer for other bytes is a failure like
   any other, and none of it is written.
2. The file is cut into chunks of 8 MB, vget's size. A pool of workers, one stream each (12 by
   default, vget's number; `connections` in settings.toml, 1 to 64), takes the next chunk until
   none is left, each written at its offset into `<name>.part`, which has the file's full size
   from the start, by a writer thread. Nothing else is asked of the server: larger chunks, an idle
   stream taking over the tail of a slow one, and a crawling stream replaced were all tried on
   2026-10-16, and every request more was one more that PikPak answered with 503. `<name>.part` and
   `<name>.part.json` are opened without following a symbolic link, and must be regular files: a
   link put under those names in the download folder is refused, not written through. The folders
   on the way are reached from the download folder one name at a time, without following a link
   either (openat with O_NOFOLLOW, `transfer::Folder`), and the finished file is renamed, and the
   partial files removed, within the folder so reached: a link put in place of a folder under the
   download folder, or a path that climbs out of it, sends nothing anywhere else. The download
   folder itself is the user's choice and is followed wherever it leads.
3. A server may answer a request for a file with a redirect to where the file is: PikPak answers
   every one that way, with a signed link to a node of its CDN, and another node each time. A
   stream keeps the address it was sent to and asks there for its next chunk, without going by the
   server again, for as long as that address answers with the bytes asked for. So a file costs the
   server a request a stream, not a request a chunk, and each stream stays on a connection that is
   up to speed (what that is worth is under What PikPak does, below). The account goes along only
   where it went along with the redirect: never to another origin. An address that stops
   answering, whatever the reason (the link ran out, the node is gone), is given up, and the
   stream asks the server again as it did for its first chunk; that is not a try that failed. A
   server whose links are good for one answer each is found out after three of them refused with
   none taken: every chunk of that file then goes by the server, as all did before.
4. `<name>.part.json` records which chunks are done, the address they came from (the server's, not
   a node's) and the server's Last-Modified for the file. Retry, or a later download of the same
   file, goes on from there: "12 MB of 48 MB kept"; a `.part` of another file of the same size, or
   of this file changed on the server since, is not gone on from.
5. A chunk that fails is tried again from the last byte written, up to ten times, after a pause that
   grows from half a second to eight, whatever the failure: a dropped connection, a 404 from a CDN
   node that does not have the file yet (PikPak does that), a 200 where a 206 was due; so is the
   first request. Only the disk stops a file at once: a file is refused before it starts when the
   disk has not its size and a quarter of a gigabyte to spare, and one of unknown size stops when
   the disk is that nearly full. A server that answers 429, 502, 503 or 504 is
   busy, not broken: PikPak does that while it fetches a file from cold storage, and when it is
   pressed. A node the request was sent on to that says so is asked once more, at once: PikPak's
   nodes say it to one request in thirty, and take the same request a moment later. When it is the
   server itself, or the node says it twice, every stream that has to ask the server holds back
   two seconds before it does, while the streams that have their addresses go on, and the file
   waits up to five minutes for the server before it is given up on; such answers are not counted
   as tries, and the page says "Server busy (HTTP 503), trying again…" only once nothing has come
   for five seconds (a 503 or two in passing is nothing to tell of). A server that answers 200
   to a range gets the file over one connection.
6. Done, `.part` takes the file's name, or "name (2).ext" when that name is taken, and the file is
   marked as the download it is (macOS's quarantine, as a browser marks what it saves, with the
   file's address and without the account): the Finder says where it came from, and Gatekeeper
   looks at it as at any download. A photo or video saved from a chat into the user's Downloads
   folder is marked the same way.

Two files are on their way at a time; the others wait their turn, and one whose destination is in
use by a file on its way (the same name from elsewhere; a folder and a file within it) waits for
that one, so that two never write one `.part`. While any is, the app tells macOS
it is busy (an NSProcessInfo activity): App Nap does not slow it down when the window is in the
background, and the Mac does not go to sleep on its own. The speed shown is over the last ten
seconds; what a CDN gives varies from minute to minute by a factor of two, and the figure follows
it. Which protocol a server speaks is in the log, not on the page.

What the engine does goes line by line into `downloads.log` next to settings.toml: each first
request with the protocol, each chunk with the host it came from and whether the stream asked
there directly, how long the answer took and how fast the bytes came, every retry and why, each
listing. It starts afresh past 8 MB, and shows addresses without the account
or query that may be in them (a CDN's signed link). When a server is slow, that file says
where the time goes. Cancel keeps the `.part` files for a retry; Remove from list takes a stopped or
finished file off the list, and a stopped one's `.part` files with it (removing is giving up); Clear
finished takes every finished file off the list and deletes nothing.

WebDAV itself is `src/downloads/webdav.rs`: PROPFIND with depth 1 for a folder's listing (and depth 0
to check a server), the 207 Multi-Status answer parsed with roxmltree, Basic authentication, addresses
percent-encoded by segment. An entry whose name is not a name (empty, "." or "..", or with a "/" in
it) is left out of a listing, and the engine refuses it again before writing: the names become paths
under the download folder, and a server does not get to say where a file lands. A listing's body
must come within thirty seconds between its pieces and ten minutes in all. A folder download lists
at most 100,000 files and goes at most 64 folders deep, each folder once.

HTTP is hyper (`src/downloads/http.rs`), HTTP/2 where the server offers it and HTTP/1.1 elsewhere, on
a tokio runtime of the engine's own, with the flow-control windows set like Go's transport (4 MB per
stream, 32 MB per connection; hyper's defaults would cap a stream at a few hundred kilobytes per
second across an ocean). Redirects are followed, the credentials left behind when the origin changes
(the scheme, the host or the port), and a redirect from https to http is refused rather than followed.
TLS is rustls with the platform's trust store: a certificate the Mac trusts, including one you
trusted yourself in Keychain Access, passes.

What PikPak does. Its WebDAV host (HTTP/2, in Singapore) answers every file request with a
redirect to a CDN node, `dl-z01a-00xx.mypikpak.net`, which speaks HTTP/1.1 only. Measured on
2026-11-28 from California, 185 ms away from both: a new connection to a node takes half a second
to open and two more to get up to speed, and then carries 22 MB/s by itself (macOS's receive
window of 4 MB is what holds it there); left idle, it starts over. Asked through the server for
every chunk, each stream was sent to another node each time, so that every 8 MB chunk cost two
round trips and a start from slow, and was over before its connection was up to speed: twelve
streams brought 40 to 48 MB/s. With the addresses kept (step 3), the same twelve streams, in turns
with the old way, brought 62, and a file of 7.7 GB that had taken 191 seconds that evening came in
128, the same to the byte, with 14 requests to the server where there had been 974. What holds
twelve streams to some 60 to 65 MB/s is then the path, not the engine: 24 streams, or receive
buffers of 8 MB, added little or nothing that evening. A node answers 503 to about one request in
thirty, and to half the links it sees for the first time when several come together; asked again
at once it takes the same request, which is why a stream asks once more (step 5). The
measurements of 2026-10-16 (the same speed as vget with vget's numbers; more streams, larger
chunks and a taken tail for 60 on average, and 503s with them) were of an engine that asked the
server for every chunk, as vget does. vget is where the engine came from, not what it is held to
(the maintainer's word of 2026-11-28).

## FTP, FTPS and SFTP

Since 0.6.0 a server speaks one of four protocols, chosen when it is added; `src/downloads/remote.rs`
puts one face on the three clients, and the page and the queue do not care which:

- **WebDAV** as above: `webdav.rs`, with the engine of `transfer.rs`.
- **FTP and FTPS** (`ftp.rs`, over suppaftp, blocking): the address is a host and, after a /, a
  folder under the one the account lands in ("sb.example.net/films"); the port is 21, or 990 for
  FTPS, unless given. FTPS is TLS from the first byte on 990 and AUTH TLS on any other port,
  trusting what the Mac trusts, as the HTTP client does. The connection, the welcome and the login
  each wait twenty seconds at most, a read after that a minute, so that a server that takes the
  connection and says nothing does not hold the servers' thread; a data connection goes to the
  address the control connection reached, whatever address PASV names, so that a server cannot
  send the client to another machine, or to the Mac itself. A listing is MLSD where the server has
  it, LIST parsed otherwise; a listing is read as it comes and held to 32 MB, 64 KB a line and
  200,000 entries, so that a server that never ends its listing is cut off, not kept in memory. A
  file comes over one stream, since FTP gives a start but never an end: no chunks, no several
  connections; a stopped file goes on from the end of its `.part` with REST, when the `.part.json`
  beside it says the `.part` is this file's, at this address and in this version (its size and
  its MDTM time); a `.part` of another file of the same name, of this file changed on the server,
  or with no `.part.json` to say whose it is, starts afresh. A server that sends more than the
  size it gave is stopped at that size, and the room on the disk is asked about every 256 MB as
  the bytes come, as the WebDAV engine asks. Plain FTP sends the password in the clear, and the
  form says so in red.
- **SFTP** (`sftp.rs`, over russh and russh-sftp: SSH in Rust, on the downloads' tokio runtime):
  the address is a host and a folder as for FTP, the port 22 unless given; the account signs in
  with its password (a key waits for another version). The server's key is shown to the user
  before the password goes out (the design's eighth round, "SSH 服务器密钥确认"): the first time a
  server is reached, at Test connection or the first listing, a dialog asks, with the key's kind
  and its SHA256 fingerprint to compare with the one the server's owner gave, as ssh asks; trusted,
  the key goes into the database (`ssh_hosts`, by host and port, with the day) and is not asked
  about again; a server showing another key later is refused the same way, the trusted and the
  shown fingerprints one above the other, Don't connect the safe answer and Trust new key an
  outline in red. Not trusted, the folder says "Not connected yet. Check this server's key first"
  with a Check key button, the server's row "Key not checked" (or "Key changed", in red), and a
  test "Not connected: you didn't trust the server's key. Your password wasn't sent." A download
  that meets such a key in the background stops with "Paused until you check the server's key"
  and a Check key button of its own, without a dialog; trusting the key, from anywhere, lets the
  downloads paused on it go on. The server's form shows the trusted key (kind, fingerprint, the
  day) with Forget this key, which has the next connection ask again. The sessions of one transfer
  or one folder walk share the trusted key, so none of them trusts a key of its own. A file comes in 8 MB chunks over up
  to as many sessions as the connections setting, each its own SSH connection, written at their
  places in the `.part` and marked in the `.part.json` of the WebDAV engine, so a stopped file
  goes on where it was. On a seedbox, SFTP is also the way that does not count against the monthly
  upload quota that WebDAV and HTTP downloads do (2026-10-23, ultra.cc's own docs).

Test connection lists the root whatever the protocol; "ranges" is SFTP's always and FTP's never.
Copy link gives `sftp://me@host:2222/films/film.mkv` or `ftps://…` for those servers.

## Where things are kept

- `settings.toml`: `[downloads]` has `folder` (empty for the default, `~/Documents/FinchGram/webdav`;
  each server's files go into a folder named after it under there), `connections` and
  `queue_shown`. That is all of it: the file is for preferences.
- The servers, with their passwords, are in the app's database, `finchgram.db` next to it: a
  plain SQLite file any tool opens, the `servers` table with the protocol, the address, the port,
  the account of each and whether the user allows changes on it (`allow_changes`, layout 4, 0 for
  every server of before; since layout 10 each row carries a tag under the Keychain's key, over
  the server and that switch, and a row that says yes without it allows nothing); only the
  password column is sealed (AES-256-GCM) under a random key
  kept in the macOS Keychain under "FinchGram" (the account "database"), in the login keychain
  only, where only this app reads it (docs/architecture.md, The app's database), and sealed to its
  server: the protocol, the address, the port and the account are the seal's additional data, so
  that the sealed text moved into a row that names another server does not open there (a program
  that could write the file could otherwise point a server at itself and have the app send it the
  password; the passwords of 0.6.0 to 0.6.2 were sealed again that way at the first start of the
  layout after). Keychain items
  belong to the app's signing identity, and releases are signed with North Brookville LLC's Apple
  Developer ID (docs/conventions.md), which macOS trusts across updates. The SSH servers' keys the
  user trusted are in the `ssh_hosts` table, in the clear, with the day each was trusted and a tag
  under the Keychain's key over the host, the port, the key and the day, so that a key swapped in
  the file is a key not trusted: the server shows its key again. On the wire a WebDAV password is Basic authentication:
  base64, so plain over http on the LAN, and encrypted only by TLS over https; plain FTP sends it
  in the clear too, FTPS and SFTP never do.
  Versions 0.4.11 to 0.4.13 gave the item an access list open to any application as a way around
  it; the prompt stayed, so 0.4.14 took that out again. An item those versions stored keeps the
  list it was given; saving the server again in the form stores a fresh one under the usual list,
  this application only.
- Deleting FinchGram does not delete any of this, as with any Mac app: the Application Support
  folder stays, and so do the Keychain items (Keychain Access → search "FinchGram" → delete).

## Not there yet

- A self-signed certificate, the default on a NAS, is refused unless the Mac trusts it: use http on
  the LAN, get a real certificate (most NAS can get one from Let's Encrypt), or open the NAS's
  certificate in Keychain Access and set it to Always Trust. A "trust this certificate" choice in
  the app is not built.
- Basic authentication only: no Digest, no tokens, no proxy settings.
- A file is fetched whole before it opens; nothing streams.
- No sorting of the table beyond folders first and names in order, no sizes of folders.
- An upload starts over after a stop (no resume), goes to the folder looked at only, and takes
  files, not folders; nothing is copied between servers; a folder is not merged into one of the same
  name (Replace puts the new one in its place).

## How it is built

- `src/downloads/mod.rs`: the page's state on the UI thread, one worker thread ("servers") for
  listings, checks, the form's test and the Move dialog's folders, one thread per file on its way
  (down or up), with the engine's own chunk workers inside it, and one thread per batch of changes
  ("changes"). Answers come back through `slint::invoke_from_event_loop`; there is no
  async runtime, as everywhere in the app.
- `src/platform/`: the folder chooser (NSOpenPanel) and the Keychain (objc2-security).
- `ui/downloads.slint` (the global the page and Rust share), `ui/pages/downloads.slint` (the page,
  its menus and its words, drawn with Look's tokens so one page serves the three themes),
  `src/telegram/viewer.rs` (`view_file`: a downloaded photo or video in the viewer).
- `cargo test downloads`: the listing parser, the addresses, and the engine against a file server
  on the loopback: chunks over several connections, going on from an earlier try, one stream without
  ranges, a failed chunk tried again, a refused password, a cancel; a server that redirects to
  another (the address kept, lost, busy, and good for one answer only); the names of the ninth
  round ("name (2).ext", a folder that cannot move into itself, a refusal's words).
