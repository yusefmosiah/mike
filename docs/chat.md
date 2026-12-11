# Chat

A conversation is a tree of messages. A turn streams from the model over SSE,
and the server owns the run so a dropped connection or a restart does not lose
it.

## Every conversation runs in a workstation

Code mode is the only mode: the model's one tool is `run_python`, a persistent
Python session in the workstation of the person who started the thread, and
every other capability is a function or object there. There is no
conversation without a workstation. A turn that has nowhere to run Python is
refused before the model is called (`runLLMStream` in
`modules/chat/engine/streaming.ts`), and the person is told why:

- the pool is full, the VM is resetting or it could not be reached
  (`resolveWorkstation` in `lib/workstation/assignments.ts` supplies the
  message);
- the installation has no workstations configured;
- the thread's starter no longer has an account, so its workstation is gone;
- the sender does not own the thread's workstation and the surface cannot ask
  its owner (the experimental guest feature).

Development and the test suites have no VMs; `CODE_MODE_LOCAL_KERNEL_DIR` runs
kernels as local `python3` processes instead (never in production). The
background memory review follows the same rule: it retries when it cannot
reach the person's workstation, and never runs without one.

## Personal connectors stay out of shared turns

The sender's MCP connectors, Google Drive, Gmail and Calendar, and their
connected computer act as them, and what they return lands in the transcript.
A turn that other people can see (a chat shared with specific people, an org
chat, a chat in a shared project) or a guest's turn in someone else's thread
does not load them, so the model is never shown them, and a call for one that
arrives anyway is answered as an unavailable tool without running
(`personalToolsFenced` in `modules/chat/engine/streaming.ts`,
`isPersonalTool` in `modules/chat/engine/tools/personalTools.ts`). The routes
decide the audience as they do for memory (`memorySharedAudience`), and a
guest is a sender who did not start the thread.

## Streaming reader

The web chat reader does not impose a byte-idle deadline on an established
SSE connection. Silence alone does not fail the reader or trigger a reconnect;
later frames continue the same answer. Premature EOF before `[DONE]` on a named
turn reconnects by cursor, `404 turn_not_found` after the replay window
resolves to the saved answer in chat history, returning the app to the
foreground reconciles the turn, and explicit Stop surfaces as an abort across
reconnect waits and re-attachment.

## Surfaces

- **Chats:** list, create, read, rename and delete under `/chat`; project
  chats send at `POST /projects/:projectId/chat`.
- **Turn runs:** `POST /chat` (and the project route) stream a turn;
  `GET /chat/:chatId/turn/:turnId/stream` reattaches to a run after a
  reconnect, and `POST .../stop` stops it. Interrupted answers resume and a
  spoken-prefix record is stored with
  `PUT /chat/:chatId/messages/:messageId/spoken`.
- **Tree:** `POST /chat/:chatId/branches`, `/leaf` and `/fork` move or copy
  branches; `GET /chat/:chatId/path` reads the active path and the siblings
  endpoint exposes alternatives.
- **Sharing:** `people` and `access` list and manage who can read a thread;
  a note (`POST /chat/:chatId/notes`) is a message that does not ask for a
  reply. One answer generates at a time per thread.
- **Approvals:** code-mode write approvals and guest revocations are listed
  and decided under `/chat/:chatId/code-approvals`.
- **Attachments:** documents, images and saved web-page snapshots travel with
  the turn; `GET /chat/:chatId/web-pages/:snapshotId` serves a saved page.
  A document or link can be shown inline in an answer with `show_media`.
- **Questions:** `ask_inputs` pauses the turn on a card for choices, text or
  document uploads instead of guessing.

Subagents have their own page ([Subagents](subagents.md)). The turn machinery
— preparation, streaming, compaction and run resumption — is described in
[Backend architecture](backend-architecture.md).

State as of 2026-10-27; re-read `backend/src/modules/chat/` and
`backend/src/modules/project-chat/` before relying on the route list.
