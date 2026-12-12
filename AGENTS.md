# Repository Instructions

## Scope

These instructions apply to the entire repository. Keep changes focused,
preserve unrelated work in the tree, and follow the more detailed guidance in
`CONTRIBUTING.md` and `docs/` when working in a documented subsystem.

The repository requires Node.js 22 or newer and contains three applications:

- `frontend/`: Next.js web application.
- `backend/`: Express API, document processing, database access, and LLM
  integration.
- `word-addin/`: Microsoft Word task-pane add-in.

The root `e2e/` directory contains the web application's Playwright tests.

The product's name is a per-install setting in `packages/brand/brand.json`
(see its README). Never write the name literally in text people see: read it
from `@/app/lib/brand` in the web app, `@brand` in the add-in, or
`backend/src/lib/brand.ts` in the API, or better, word the text so it does not need the name.

## UI and Design

Read `docs/design-system.md` before making a non-trivial UI change. It is the
source of truth for tokens, spacing, surfaces, primitives, and accessibility.

Informational labels and statuses should normally be plain text rather than
decorative pill badges unless a pill is specifically requested. This does not
apply to established interactive pill controls such as `PillButton`,
`TabPillButton`, and `OptionPill`.

Keep ordinary account identifiers and their permission/status text fully visible.
Do not truncate a normal-length email or hide its status to make a compact card
fit. Put independent information on separate lines, allow long unbroken values
to wrap, and let controls or cards reflow based on available container width.
Verify both realistic and unusually long content at narrow widths; match loading
states to the same layout. See the content-fitting rules in `docs/design-system.md`.

Before creating UI markup, search these locations in order:

1. `frontend/src/app/components/ui/` contains reusable web primitives such as
   buttons, inputs, dropdowns, search, empty states, and liquid-glass surfaces.
2. `frontend/src/shared/ui/` contains framework-light components rendered by
   both the web app and Word add-in. Files use the `XxxUI.tsx` convention, with
   thin web adapters or re-exports in `frontend/src/app/components/ui/` where
   appropriate. Code here must not import from `frontend/src/app/`.
3. `frontend/src/app/components/shared/` contains web-app building blocks that
   understand the application shell, including `PageHeader`,
   `TablePrimitive`, `TableToolbar`, `FileDirectory`, and side panels.
4. `frontend/src/app/components/modals/` and
   `frontend/src/app/components/popups/` contain the established modal,
   confirmation, and warning patterns.
5. `frontend/src/app/components/<feature>/` contains feature-specific web
   components. Keep one-off feature behavior here instead of turning it into a
   primitive prematurely.

For add-in-only work, low-level controls live in `word-addin/src/shared/ui/`
and reusable task-pane compositions live in
`word-addin/src/taskpane/components/primitives/`. If a component must render in
both the web app and add-in, prefer `frontend/src/shared/ui/`. When adding a
cross-target file there, also add its `@source` entry to
`word-addin/src/taskpane/styles.css` so Tailwind discovers its classes.

The web app is configured for shadcn's `new-york` style in
`frontend/components.json`. If no existing primitive fits a non-trivial
interaction, add the shadcn component from the `frontend/` directory so it
lands in `src/app/components/ui/`. Do not add a new UI dependency when an
existing primitive or Tailwind can solve the problem.

Design changes should follow the existing liquid-glass theme, use borders
sparingly, and use Lucide icons. Prefer the tokens and shared class constants
in `frontend/src/app/globals.css` and
`frontend/src/app/components/ui/liquid-surface.ts` over raw palette values,
custom hex colors, or copied shadow strings.

When changing layout or spacing, update the corresponding loading state at the
same time. Table skeleton helpers (`SkeletonLine` and `SkeletonDot`) live in
`frontend/src/app/components/shared/TablePrimitive.tsx`; the shared full-screen
gate is `frontend/src/app/components/shared/FullScreenLoader.tsx`. Many feature
loading states are colocated with their component, so search for
`animate-pulse`, `SkeletonLine`, and `SkeletonDot` in the affected feature.

Preserve the accessibility baseline:

- Every interactive element needs a visible focus indicator.
- Icon-only buttons need an accessible name, normally `aria-label`.
- Non-submit buttons inside forms need `type="button"`.
- Selection and toggle state must be represented with the appropriate ARIA
  attribute, not color alone.
- Use a native checkbox with `TABLE_CHECKBOX_CLASS` from
  `TablePrimitive.tsx` for standalone checkbox inputs. `CheckSquare` is the
  directory/picker row selection visual and is decorative by default.

## Frontend Structure

- Route and page components live in `frontend/src/app/`.
- Shared domain types live in
  `frontend/src/app/components/shared/types.ts`.
- Calls to the Express backend belong in `frontend/src/app/lib/mikeApi.ts` so
  authentication, API error parsing, and request behavior stay consistent.
- Reusable client behavior belongs in `frontend/src/app/hooks/` or
  `frontend/src/app/lib/`, with a colocated `*.test.ts` or `*.test.tsx` file.
- Use the `@/` alias for imports rooted at `frontend/src/`.
- Production frontend code must not import anything outside `frontend/`
  except through a `paths` alias in `frontend/tsconfig.json` whose target
  `frontend/Dockerfile` copies into the image. Test files may import shared
  fixtures and add-in sources because `frontend/tsconfig.build.json` keeps
  them out of `next build`; `frontend/src/__tests__/architecture.test.ts`
  enforces both rules.

Do not expose raw backend, database, provider, or stack errors in the UI. Map
known 4xx responses to intentional messages and use the generic fallback
helpers in `frontend/src/app/lib/userFacingError.ts` for unexpected failures.

## Backend Structure

- Read `docs/backend-architecture.md` before adding or moving backend code.
  It is the source of truth for the module layout, the layering rules, and
  the test that enforces them.
- `backend/src/app.ts` configures Express, middleware, rate limits, and mounts
  one router per module.
- HTTP handlers and their domain logic live in
  `backend/src/modules/<domain>/`. `<name>.routes.ts` is the HTTP layer: it
  parses params/query/body, calls the service, and maps typed results onto
  status codes and JSON; it never queries the database. `<name>.service.ts`
  is the module's facade (named re-exports only, exactly one per module) and,
  for small modules, the implementation. Service code takes an explicit
  `db: Db` (from `backend/src/lib/db/`; Scripta's chainable query builder over
  a direct Postgres connection)
  plus request-derived
  primitives, returns typed results (`ServiceResult<T>` from
  `backend/src/lib/serviceResult.ts` for new code), and never touches
  `req`/`res`. SSE streaming loops are the one deliberate exception and stay
  in the routes file.
- Large modules split the service into topic files (`<name>.<topic>.ts`)
  behind the facade. Import a module from outside (another module, a worker,
  a job, `app.ts`) only through that facade.
- `backend/src/lib/` is the shared kernel: infrastructure and cross-domain
  primitives. It must not import from `backend/src/modules/`, and neither may
  `backend/src/middleware/`. There is no `backend/src/routes/` directory; a
  new HTTP surface is a new module.
- `backend/src/__tests__/architecture.test.ts` checks these rules on every
  test run. If it fails, fix the layering rather than the test; allowlist
  entries need a comment explaining why.
- Document-version creation, activation, replacement, and deletion belong to
  `backend/src/modules/documents/`. Call its facade instead of writing version
  rows or lifecycle RPCs from another module. Callers authorize destination and
  copy-source scopes independently; the database trigger owns durable cleanup.
- Domain job bodies live in their modules; `backend/src/jobs/registry.ts`
  composes handlers and failure hooks. Keep queue transport in `lib/dbq/` and
  `workers/`, and the assistant engine in `modules/chat/engine/`.
- Shared serialized API/event declarations live in `packages/contracts/` and
  are imported with `import type` from `@mike/contracts`. Keep client display
  state local and update producer/consumer tests when changing a wire payload.
- Authentication and other request middleware live in
  `backend/src/middleware/`.
- Every model call goes through `backend/src/lib/llm/index.ts`, which runs on
  Pi Durable and pi-ai (`backend/src/lib/llm/pi/`): `providers.mts` maps
  Scripta's model ids, keys, egress, attestation and local-model tolerance onto
  pi-ai; `runtime.mts` is the durable chat loop. Chat turns need a direct
  Postgres connection (`DATABASE_URL`).
- Backend unit and integration tests live under `backend/src/__tests__/` or
  beside the relevant module as `*.test.ts`.

Keep route handlers thin when logic is reusable. Preserve authorization checks
and ownership/project-sharing boundaries on every new query or mutation. Never
send internal exception messages to clients: use the helpers in
`backend/src/lib/httpError.ts`; logging must use the redaction helpers in
`backend/src/lib/safeError.ts`. Intentional validation and permission failures
should remain explicit 4xx responses.

## Database Migrations

`backend/schema.sql` is the complete fresh-install schema.
`backend/migrations/` contains incremental changes for existing deployments.

For every new migration:

1. Use the filename `YYYYMMDD_NN_<short_name>.sql`, where the date is the
   current date and `NN` is the next unused two-digit sequence for that date.
   Inspect the directory first; never create two migrations with the same date
   and sequence. Historical filenames do not all follow the current convention.
2. Add `-- Migration date: YYYY-MM-DD` at the top.
3. Make the new migration safe to re-run where possible: use `if exists` / `if
   not exists`, `create or replace` for functions, drop-before-create for
   policies and constraints, and guarded data backfills or type changes.
4. Update `backend/schema.sql` with the migration's final database shape in the
   same change, and add the migration's filename to the `schema_migrations`
   list at the end of that file (`backend/src/__tests__/migrationLedger.test.ts`
   checks the list matches the directory). Compose needs no change: `db-init`
   mounts the whole directory.
5. Preserve RLS, grants, ownership, security-definer settings, and explicit
   `search_path` hardening when changing database objects.

Each database records the migrations it has applied in
`public.schema_migrations`; `backend/scripts/migrate.sh` (also run by Compose's
`db-init`, and so by staging) applies the files it does not list, in filename
order, exactly once, each inside a transaction with its ledger row. Do not
write `begin` / `commit` in a new migration; if it cannot run in a transaction
(for example `create index concurrently`), add a line reading
`-- migrate:no-transaction`. Never edit or rename a migration that has
shipped: deployments that ran it would not run the new version. Do not assume
every historical migration is safely replayable,
and do not apply migrations to a remote or production database unless the user
explicitly requests it and the target has been confirmed. See
`docs/deployment.md` for deployment procedure and `.github/workflows/schema-drift.yml`
for the fresh-versus-upgraded schema check.

## Verification

`docs/ci.md` is the source of truth for what CI runs, what gates the staging
deploy, the dormant features, flaky tests and coverage. Read it before
changing a workflow, a test configuration or a coverage floor.

Before pushing to `main`, run what the gating `CI` workflow runs:

```bash
npm run verify                  # backend and frontend: types, lint, builds, tests with coverage floors
npm run verify -- frontend      # one package
npm run verify -- --workers 2   # on a machine shared with other work
npm run verify -- --full        # also the Docker images
```

A red `CI` on `main` skips the staging deploy. Judge every check by its exit
code: a coverage run fails on its floors after every test passes, and the
`ERROR: Coverage for ...` lines name the gap.

While iterating, choose the smallest verification that can catch the
regression, for example one Vitest file:

```bash
npm test --prefix backend -- src/__tests__/integration/chat.routes.test.ts
npm test --prefix frontend -- src/app/components/ui/button.test.tsx
```

Other suites, run when the change calls for them (the table in `docs/ci.md`
says when):

```bash
npm run test:stack --prefix backend     # needs Docker
npm run test:dormant --prefix backend   # tabular reviews, Google Workspace, Word chat
npm run test:dormant --prefix frontend
npm run test:perf --prefix backend      # speed budgets
npm run typecheck --prefix word-addin
npm run test:e2e --prefix word-addin
npm run test:e2e                        # browser suite
npm run test:e2e:local
```

A change to a Dockerfile, a `.dockerignore`, a tsconfig, or an import that
crosses an application boundary must be verified by building the affected
image from the repository root (`npm run verify -- --full`, or for example
`docker build -f frontend/Dockerfile .`). The host-side build cannot catch a
missing build-context file because every sibling directory exists on the
host.

The stack and browser suites require their documented local services. Consult
`docs/frontend-testing.md`, `docs/e2e-ci.md`, and `docs/safe-local-testing.md`
before running them. New behavior should normally have a regression test at
the lowest useful layer: unit first, route integration second, and Playwright
only when a real browser flow is necessary. Tests must not time the code or
depend on another test's setup; `docs/ci.md` ("Flaky tests") lists the rules.

### Watching CI and the staging deploy

A push to `main` runs `CI`, and a green `CI` triggers `Deploy staging` for
the same commit. Watch both with the authenticated `gh` CLI, never
unauthenticated `curl` against the GitHub API, which is limited to 60
requests an hour:

```bash
sha=$(git rev-parse HEAD)
gh run watch "$(gh run list --commit "$sha" --workflow CI --json databaseId --jq '.[0].databaseId')" --exit-status
gh run list --commit "$sha" --workflow "Deploy staging" --json status,conclusion
gh run view <run id> --log-failed   # why a run failed
```

A `skipped` deploy means `CI` did not pass. Scheduled checks report to
standing issues labelled `nightly` and `security`; look at them when starting
work.

When changing dependencies, update the `package-lock.json` belonging to the
affected package. Before handing off work, run `git diff --check`, inspect the
diff for unrelated changes, and report which verification commands were run.

## Build Output and Disk

The Rust packages here (`packages/pqolm/`, `packages/matrix-crypto/`) produce
5 to 30 GB of build output per target folder. Worktrees and helper agents each
building into their own folder filled this machine's disk twice in one day.
These rules apply to every person and agent, and belong in every helper
agent's brief:

1. **One build folder.** All cargo builds for this repository go to
   `~/.cache/mike-cargo-target` (the build scripts default to it;
   `MIKE_CARGO_TARGET_DIR` overrides it, and CI does). Never pass a
   `--target-dir` or set `CARGO_TARGET_DIR` to a path inside a worktree or a
   scratch directory, and do not run a bare `cargo build` inside a crate
   without `CARGO_TARGET_DIR` set to the shared folder. Two builds at once
   wait on cargo's lock; that is accepted.
2. **No copies of the repository in `/private/tmp`** or any scratch
   directory. When a helper needs its own tree, make it with `lane` from the
   primary checkout (`cd ~/Dev/mike && git fetch && lane new <name> --base
   origin/main`) and remove it with `lane rm <name>` when its branch lands or
   is dropped. Do not run `git worktree add` by hand.
3. **Clean up after yourself.** Before a helper finishes, it deletes the
   build output and any tree it made, and says so in its report. Before
   finishing a task, delete target folders in worktrees you are done with:
   `scripts/gc-build-output` lists what idle worktrees hold and
   `scripts/gc-build-output --delete` removes it.
4. **Watch the disk.** Run `df -h /System/Volumes/Data` before starting a
   build and after it. Under 60 GB free: stop, clean, and tell the owner.

## Branch Names

Name branches after the change they contain, using a descriptive prefix such as
`docs/`, `fix/`, `feat/`, `refactor/`, `test/`, or `chore/` (for example,
`docs/shorten-readme-telemetry`). Never use `claude/` as a prefix.

## Pull Requests

Keep a pull request focused on one feature, bug, or cleanup. Write PR
descriptions in Markdown and include:

- Summary.
- What changed.
- Why it changed.
- Testing performed.

Do not commit secrets, API keys, private documents, `.env` files, build output,
or local test artifacts.
