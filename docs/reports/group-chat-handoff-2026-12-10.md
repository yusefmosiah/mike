# Group chat between people: handoff from the Choir research (2026-12-10)

This page hands a research program to whoever works in this repository
next. The program asked how this app could carry direct messages and group
chat between people, end-to-end encrypted with hybrid post-quantum keys.
It ran on 2026-12-09 in the Choir repository, because the design is a
protocol Choir computers also speak. Nothing was built in this repository
and nothing here has changed because of it, except this page.

Read the owner's words first. They are short and they are the authority:
[the owner's direction](https://github.com/choir-hip/go-choir/blob/main/docs/design/owner-direction-chat-protocol-2026-12-09.md).
Everything below is one agent's summary of the research and may be wrong
where it differs from the pages it links.

## What the owner has ruled

- **The feature.** "enable mike to support dms between users. this is a
  major feature"; then "such a group chat in the chat agent app".
- **Federated.** "it should be built to be federated... so anyone can host
  a server and the servers can interoperate."
- **People only in the chat — addressable threads for artifact embeds,
  never agent chat.** "by making the chat human only, with ai generated
  content as embedded content, you maintain the ux api of messaging."
  **Clarified by the owner on 2026-12-10** (correcting this page's earlier
  reading that AI output is shown as human-posted):
  > just to be clear, ai output isnt shown as human-posted. the point is
  > that threads have addresses that agents can message. but those
  > messages have to be artifact structured content, not chat. documents,
  > images, video, interactive code. but not chat messages. all of the
  > artifacts are resources with a url. external resources are treated
  > identically. its natural for chat to render embedded content.
  >
  > and humans cant address bots with a @tag.
  >
  > so that group chat stays human

  So: threads have addresses that agents can message directly; those
  agent-sent messages are attributed to the agent (never disguised as
  human-posted) and are restricted to structured artifact resources
  (documents, images, video, interactive code — never conversational chat
  messages). Every artifact is a URL resource, external URL resources are
  treated identically, and the chat client renders them natively as
  embedded content. Humans cannot `@tag` or summon bots from the chat, so
  group conversation stays human-to-human. An organisation shares
  computers, not an agent.
- **Hybrid post-quantum encryption** is part of the feature.
- **2026-12-10, three answers:** "yes on 1 and 3. for 2: name, defer
  rename". Asked as: (1) leave to change this repository, (2) the name,
  (3) whether Matrix with our own handshake is still the direction. So
  this repository may be changed for this work, the direction below
  stands, and nothing is renamed now.

Before those answers the owner had limited the handshake work to "Cheap
groundwork only", with no app work. The reading here is that leave to
change this repository opens app work in it. That is a reading, not the
owner's words; ask if a step depends on it.

## The direction

1. **Rooms are stock Matrix homeservers.** We do not write our own
   server. With agents out of the room, the chat layer is plain federated
   messaging, which Matrix already is, with a client library, report,
   block and moderation written.
2. **Room keys travel under a hybrid handshake of our own**, ML-KEM-768
   with X25519, in the shape of Signal's PQXDH, written on Matrix's own
   crypto library. Stock Matrix encryption is classical.
3. **This is an interim, with conditions** set by the post-quantum
   program: no classical fallback (so our encrypted rooms are readable
   only by our clients), server key backup off, an audit before the words
   "post-quantum" are used anywhere, and MLS (RFC 9420) as the named exit.
4. **Set aside, each with reasons written down:** our own hub on MLS (the
   fallback if the handshake cannot be contained), libsignal (no browser
   build, AGPL only), SimpleX (groups not post-quantum, relays do not
   interoperate, no web client), the AT Protocol (not a messaging system).

## What was run, and what was not

- Two stock homeservers federated, carrying a post-quantum prekey and a
  room key between them.
- The hybrid handshake ran in a browser on the published Matrix crypto
  library with no change to it, carried a real room key between the two
  homes, and an unmodified Matrix client in the room could not read the
  message.
- By the "cheap groundwork" ruling: a written specification, checks that
  fail closed, the standard's ML-KEM vectors run in the browser build,
  and a second implementation of the key derivation in Go that agrees
  with the Rust one on sixteen handshake vectors.
- **Not done:** any client. The Matrix SDK's crypto layer above the
  library still has to learn the new algorithm (both prekey kinds
  uploaded, replenished and claimed, a last-resort ML-KEM prekey,
  classical sessions refused, key backup off). The research estimated 15
  to 30 agent-hours and called it a patch to a 72,000-line crate we do
  not own.
- **Unreviewed and unaudited.** One author wrote the specification, both
  implementations and the tests. Two design reviews by the post-quantum
  program's lead are the only second reading.

The experiment code is in no repository. A copy without build output is
on the build Mac at
`~/Documents/choir-design-notes-2026-12-09/chat-research/` (`exp-pqolm`
is the handshake in Rust, its browser surface, the Go cross-check and the
vectors; `exp-matrix` is the two-homeserver run). Where it should live is
not decided.

## What this touches in this repository

These are the research's findings of 2026-12-09 about this code. They
were not re-read for this page.

- **Shared threads are the model the owner moved away from**, and the
  report names three defects in them: every message summons the agent,
  the sender's connectors are loaded into a shared turn, and code runs in
  the starter's workstation. The design does not grow shared threads.
- **The phone app cannot be an end-to-end client as it is.** It loads its
  code from the server at each launch, so the server could change what
  holds the keys. The design bundles the chat client and its encryption
  inside the signed app. The same shell is named as the main App Store
  risk.
- **The name.** The product name is already a per-install setting
  (`packages/brand/brand.json`). The rename is deferred. Until the owner
  sets a name, make nothing that fixes one: no store record, bundle
  identifier, application id, associated domain or push topic. Keep
  protocol labels free of the name.
- **Convergence.** A workstation here is planned to become a Choir
  computer, and the long-term shape is this app as an app and agent
  inside a Choir computer. The protocol and its identities must not
  assume the workstation as it is today.

## Where to start

In this order, unless the owner says otherwise.

1. **Take the sender's connectors out of shared turns** (the goal file's
   station R2). It needs no protocol, it closes a leak that exists today,
   and it was waiting only on leave to change this repository. Read the
   code and confirm the defect before changing anything; the finding is a
   day old and one agent's.
2. **The handshake in a real client** (station R2a, continued): the
   change in the SDK's crypto layer, starting from the specification and
   the scratch code above. Decide first where that code lives.
3. **Then the rest in the goal file's order:** identity, one home with
   rooms of people and the bundled client, the safety minimum (consent
   before contact, report, block), a second home to prove federation,
   embeds, the organisation flow.

The goal file is a draft and has not been reviewed. It carries 24
decisions for the owner, each with a default that holds until the owner
rules. Three are now ruled (this repository, the direction, the name).
The ones most likely to matter first are whether chat relates to the
precommitment record protocol, what an agent may do in a room, which
homes exist, and who orders a room with members at several homes.

## Do not

- Claim "post-quantum" in any text people see before an audit.
- Add a classical fallback to an encrypted room.
- Let an agent post conversational chat messages to a human room, let
  humans `@tag`/summon bots in a human room, disguise AI-delivered
  artifacts as human-posted, or silently feed a human room's messages to
  an agent.
- Deploy, sign up for, or spend anything without the owner's word. The
  research installed and deployed nothing.

## Compiled mission

The end-to-end execution plan compiled from this handoff, the Choir
research pages, the `exp-pqolm` scratch groundwork, and the owner's
2026-12-10 clarification is in
[goals/mission-21-group-chat.md](../../goals/mission-21-group-chat.md).

## The pages

All in the Choir repository, on its main branch.

| Page | What it is |
| --- | --- |
| [The owner's direction](https://github.com/choir-hip/go-choir/blob/main/docs/design/owner-direction-chat-protocol-2026-12-09.md) | every word the owner said, with the lead's readings kept apart |
| [The research report](https://github.com/choir-hip/go-choir/blob/main/docs/research/chat-protocol-2026-12-09/README.md) | the synthesis; appendices A to V beside it |
| [Appendix B](https://github.com/choir-hip/go-choir/blob/main/docs/research/chat-protocol-2026-12-09/appendix-b-product.md) and [appendix G](https://github.com/choir-hip/go-choir/blob/main/docs/research/chat-protocol-2026-12-09/appendix-g-app-store-onboarding.md) | this app as it was read: shared threads, the phone shell, the store |
| [Appendix I](https://github.com/choir-hip/go-choir/blob/main/docs/research/chat-protocol-2026-12-09/appendix-i-build-or-adopt.md), [J](https://github.com/choir-hip/go-choir/blob/main/docs/research/chat-protocol-2026-12-09/appendix-j-adopt-matrix.md) | build or adopt, and Matrix in detail |
| [Appendix R](https://github.com/choir-hip/go-choir/blob/main/docs/research/chat-protocol-2026-12-09/appendix-r-rerank-and-experiment.md), [S](https://github.com/choir-hip/go-choir/blob/main/docs/research/chat-protocol-2026-12-09/appendix-s-hybrid-handshake-experiment.md), [T](https://github.com/choir-hip/go-choir/blob/main/docs/research/chat-protocol-2026-12-09/appendix-t-handshake-analysis.md), [U](https://github.com/choir-hip/go-choir/blob/main/docs/research/chat-protocol-2026-12-09/appendix-u-handshake-groundwork-run.md) | the experiments, the analysis and the groundwork run |
| [The handshake specification](https://github.com/choir-hip/go-choir/blob/main/docs/design/hybrid-olm-handshake-spec-2026-12-09.md) | what the handshake is, byte for byte |
| [The design sketch](https://github.com/choir-hip/go-choir/blob/main/docs/design/room-protocol-sketch-2026-12-09.md) | rooms, homes, embeds and shared computers drawn |
| [The goal file draft](https://github.com/choir-hip/go-choir/blob/main/docs/definitions/choir-chat-protocol-2026-12-09.md) | stations R0 to R13, the decisions and their defaults, the owner's rulings |
| [The post-quantum report](https://github.com/choir-hip/go-choir/blob/main/docs/research/postquantum-2026-12-09/README.md) | the program this one depends on; its appendices M to P are about messaging and review the handshake |
| [This app inside a Choir computer](https://github.com/choir-hip/go-choir/blob/main/docs/design/mike-as-a-chat-client-of-a-choir-computer-2026-12-01.md) | a scoping of the convergence, corrected by the owner the same day |

## This repository when the page was written

`origin/main` was `dac05fbf`. The primary checkout on the build Mac was on
`main` one commit behind it, with untracked files that are the owner's:
two WireGuard research documents, `reports/` and `research_notes/`. They
were left alone.
