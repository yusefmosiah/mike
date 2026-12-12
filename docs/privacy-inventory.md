# Privacy inventory

What personal data the web app, the API, the Word add-in and the phone app
collect, keep, and send to other parties, read from the code on `main` on
2026-12-12. The public Privacy Policy draft (`/privacy`,
`frontend/src/app/(public)/privacy/page.tsx`) is written from this page and
must stay consistent with it and with [deletion-policy.md](deletion-policy.md).
Mission 21, station S8; tracked in [app-store-readiness.md](app-store-readiness.md).

This is an engineering inventory, not legal advice. Each install is run by an
organisation on its own server, so "the operator" below is that
organisation: it chooses which optional services are switched on, and it is
the party the Privacy Policy names ([public-pages.md](public-pages.md)).

**Not checked** marks what nobody has traced yet. It is not a claim either way.

## Sent to third parties by default

Two things leave an install without the operator choosing them:

1. **Error reports go to the maintainers' Sentry by default.** The backend,
   the web app (browser and Next server) and the Word add-in each fall back to
   a built-in Sentry project unless `SENTRY_DISABLED=true` or the operator sets
   their own DSN (`frontend/src/shared/lib/sentryEvent.ts`, `MIKE_SENTRY_DSN`
   and `resolveDsn`; `.env.example`; [observability.md](observability.md),
   "Public DSNs and default-on reporting"). The outbound boundary keeps only
   error events and strips request URLs, headers, bodies, user objects,
   breadcrumbs and error messages; source paths and line numbers, release,
   environment, UUID correlation ids and bounded error codes remain
   ([sentry-data-audit.md](sentry-data-audit.md)). Sentry is a US service. An
   operator who must not send anything to a third party has to opt out. **The
   owner should decide whether the default stays on for self-hosted installs;
   the Privacy Policy draft describes it as configurable and tells the reader
   to ask the operator.**
2. **Model downloads for in-browser speech** come from Hugging Face when a
   person turns on in-browser voice (`frontend/src/app/lib/voice/browserModels.ts`,
   `frontend/src/app/lib/voice/web/models.ts`). That request carries the
   visitor's IP address and browser details, not their content. It happens only
   when the feature is used.

Everything else below that reaches a third party does so only because the
operator configured that service.

## Inventory

| Category | What is collected or kept | Where it lives | Sent to a third party? | Source |
| --- | --- | --- | --- | --- |
| Account and sign-in | Email, password hash, MFA factors, sessions, sign-in method records and GoTrue's audit log of credential changes | Postgres (`auth` schema, GoTrue) on the operator's server | No, unless Google sign-in is configured (`GOTRUE_EXTERNAL_GOOGLE_*`); it is hidden on the web sign-in page | `docker-compose.yml` (`auth`), `backend/src/lib/gotrue.ts`, `frontend/src/app/components/auth/GoogleAuthButton.tsx` |
| Profile | Display name, organisation, jurisdiction, practice setting, professional title, email copy | `public.user_profiles` | No | `backend/schema.sql` |
| Session cookie | `mike-session` (or `__Host-mike-session` over HTTPS), HTTP-only, up to 400 days, split into chunks when long; a PKCE verifier cookie during OAuth | The visitor's browser | No | `backend/src/lib/authSession.ts` |
| Browser storage | Sidebar state; unsent message drafts and queued messages per chat (`mike.composerDraft.v1:*`, `mike.composerQueue.v1:*`); voice preferences and downloaded speech models | The visitor's browser (local storage, cache) | No (speech models are downloaded from Hugging Face, above) | `frontend/src/app/lib/chatDraft.ts`, `chatQueue.ts`, `frontend/src/app/lib/voice/` |
| Documents | Uploaded files and their extracted text, versions, generated documents, exports | Object storage the operator configures (S3-compatible; `R2_*` settings; local Compose runs its own `storage` service) and Postgres | Not by storage itself; document text goes to the model provider when a chat uses it (next row) | `backend/src/lib/storage.ts`, `backend/src/modules/documents/` |
| Assistant chat content | Prompts, answers, tool results, summaries, attachments list, citations | Postgres: the chat tables and the model's conversation store (Pi Durable) | **Yes: to the model provider the operator (or the person, with their own key) configures:** Anthropic, Google Gemini, OpenAI, an OpenAI-compatible endpoint, OpenRouter, Vercel AI Gateway, OpenCode Go, or a local Ollama. Each provider's own terms govern what it keeps | `backend/src/lib/llm/types.ts` (`Provider`), `backend/src/lib/llm/endpoints.ts`, `backend/src/lib/llm/pi/providers.mts` |
| Personal API keys | Model-provider keys a person adds in Settings | Postgres (`backend/src/modules/user/user.apiKeyStore.ts`) | Sent only to that provider | as cited |
| Web search and research | Search queries the assistant writes, URLs it fetches | Citation snapshots in Postgres | **Yes, when configured:** the search provider the operator chose (Keenable, Tavily, Exa or Parallel), CourtListener for case law, and the web sites fetched | `backend/src/lib/search/providers.ts`, `backend/src/lib/courtlistener.ts`, `backend/src/lib/citationSnapshots.ts` |
| Speech | Audio for transcription and text for read-aloud | Not stored by the speech route | **Yes, when server speech is used:** OpenRouter's speech models; in-browser speech stays on the device | `backend/src/modules/audio/audio.openrouter.ts` |
| Connectors | Tokens for services a person connects (MCP servers, Google Drive and Workspace, Slack) and what the assistant reads through them | Postgres (encrypted where the vault applies) | Yes, to the service the person connected; off unless they connect it. Google Workspace is a dormant feature | `backend/src/lib/mcpConnectors.ts`, `backend/src/lib/integrations/`, [connectors.md](connectors.md), [vault.md](vault.md) |
| Memory | Notes the assistant learns from chats | Postgres | Sent to the model provider as context | [memory.md](memory.md) |
| Workstation computers | Files the agent writes, disk snapshots, logs of web requests | The operator's workstation hosts | The sites the agent visits | [deletion-policy.md](deletion-policy.md), [computer-use.md](computer-use.md) |
| Publications | Documents a person publishes at a link, with optional password or sign-in gate and expiry | Postgres and object storage | Whoever has the link | [publishing.md](publishing.md) |
| Audit log | Chat title, email, model, cost, and events for publications, organisations, uploads and exports | Postgres | No | `backend/src/lib/audit.ts`, [audit-log.md](audit-log.md) |
| Organisations and sharing | Memberships, roles, sharing grants | Postgres | No | [organizations.md](organizations.md) |
| Email | Sign-up confirmation, password reset and invitation messages, sent by GoTrue | The operator's SMTP service (`GOTRUE_SMTP_*`; local Compose uses Mailpit, which sends nothing) | The operator's mail provider | `docker-compose.yml` |
| Server logs | Errors and operational events; IP addresses for rate limiting (in memory) | The operator's hosts | No (error reports: above) | `backend/src/app.ts` (rate limiter key), `backend/src/lib/log.ts`, `backend/src/lib/safeError.ts` (redacted error categories in logs) |
| Backups | Database copies | Wherever the operator keeps them | Operator's choice | [deletion-policy.md](deletion-policy.md), [recovery-drill.md](recovery-drill.md) |
| Word add-in | The same account, documents and chat content as the web app; the add-in's own error reporting (same default as above) | Same server | Same as the web app | `word-addin/src/taskpane/lib/errorReporting.ts` |
| Phone app | A shell that loads the operator's site; it holds the same cookies and browser storage as the site, and stores files the person saves | The device | Not checked beyond the shell: `mobile/capacitor.config.ts` loads one server address fixed at build time; its plugins (`mobile/plugins/`) were not traced for this page | `mobile/capacitor.config.ts`, `mobile/README.md` |

## Chat between people (off by default)

Person-to-person chat is not shipped: no chat client exists on `main`, and the
identity bridge is off unless `MATRIX_IDENTITY_ENABLED=true`
(`backend/src/lib/matrixIdentityConfig.ts`, [matrix-identity.md](matrix-identity.md)).
When an operator turns it on, each person gets an account on the operator's
Matrix homeserver with a random localpart.

What a chat-server operator (this one, and any other server a conversation
federates with) **can** see, because Matrix keeps it outside the encryption:

- who is in which room, who talks to whom, and when (room membership and
  event metadata, timestamps, sizes);
- each account's devices and their public keys, display names and avatars;
- room names, topics and other room state, which Matrix does not encrypt;
- addresses: the account ids, server names, and the IP addresses that
  connect to that server.

What it **cannot** see: the content of end-to-end encrypted messages and
attachments. Homeservers store only ciphertext; the keys stay on people's
devices, and server key backup is disabled by design (mission invariant).

The bridge itself keeps, per account, the random localpart, the server name,
a lifecycle state and timestamps (`public.matrix_accounts`); it never holds a
person's Matrix access token, devices or keys
([matrix-identity.md](matrix-identity.md)). Finding colleagues reads display
names and emails of members of an organisation the caller belongs to
(`backend/src/modules/matrix-identity/matrixIdentity.contacts.ts`).

## Deletion

What account deletion erases, and what it does not, is in
[deletion-policy.md](deletion-policy.md) ("What deletion does today"). In
short: the app's own rows, documents and memory go with the account; the
model's conversation store, citation snapshots, workstation files and backups
do not today; recipients' devices and other servers keep chat messages they
received; and a homeserver operator can reactivate an erased chat account.

## Not checked

- What each model, search or speech provider keeps: governed by the
  operator's contract with that provider.
- The phone app's native plugins (`mobile/plugins/`) and the Mac app
  (`desktop/`), beyond the shell's configuration.
- Every route that logs to the console in production: the logging helpers
  redact errors (`backend/src/lib/safeError.ts`), but individual call sites
  were not audited for this page.
- Retention periods for server logs and backups: set by the operator.
