# Public pages

The pages a visitor can read without signing in, which the App Store and
Google Play require ([app-store-readiness.md](app-store-readiness.md),
section 1): a landing page, a Privacy Policy, Terms of Use, a contact page,
and an account deletion page. Mission 21, station S8.

Each install is run by an organisation on its own server, so the pages name
that organisation (the **operator**) as the party responsible, from
configuration. Nothing in them names the people who make the software as a
service provider.

## The pages

| Route | What it is | Source |
| --- | --- | --- |
| `/` | For a visitor without a session, when turned on: what the product is, that this server is run by the operator for its own people and clients and is not a public service, and a sign-in link. Otherwise the app, as before. | `frontend/src/app/page.tsx`, `frontend/src/app/components/public/LandingPage.tsx` |
| `/privacy` | Privacy Policy (draft), written from [privacy-inventory.md](privacy-inventory.md) and [deletion-policy.md](deletion-policy.md) | `frontend/src/app/(public)/privacy/page.tsx` |
| `/terms` | Terms of Use (draft), with the acceptable-use and reporting terms the stores require for user-generated content | `frontend/src/app/(public)/terms/page.tsx` |
| `/contact` | The operator's name and contact address | `frontend/src/app/(public)/contact/page.tsx` |
| `/delete-account` | How to delete an account in the app (Settings, Delete account) and by email without it, what is erased, and what is not (draft) | `frontend/src/app/(public)/delete-account/page.tsx` |

They are server-rendered at request time, need no session, and call no API;
`frontend/src/__tests__/publicPagesWording.test.ts` keeps the signed-in API
out of their source. Like every page, they sit inside the app's providers,
so the browser still asks the API whether it has a session, as the sign-in
page does; the page content does not depend on the answer.

The sign-up page's "Terms of Use" and "Privacy Policy" links point at
`/terms` and `/privacy`.

The existing `/support` route is unchanged: it is a signed-in feedback form
(it sends a signed-out visitor away), and it posts to `/api/support`, which
no backend route answers today. `/contact` is the public support URL for the
stores.

## Settings

All are read by the Next server at request time, so changing one needs a
restart of the frontend container, not a rebuild. Compose passes them from
the root `.env` (`docker-compose.yml`, the `frontend` service).

| Variable | Default | Effect |
| --- | --- | --- |
| `PUBLIC_SITE_ENABLED` | off | `true` shows the landing page at `/` to visitors without a session and lets search engines index the public pages. Any other value, or none, leaves `/` exactly as before: a redirect into the app, which sends a signed-out visitor to sign in. |
| `PUBLIC_SITE_LEGAL_DRAFT` | on | The "Draft — not yet reviewed" line on the Privacy Policy, Terms of Use and deletion pages. Only `false` removes it. |
| `PUBLIC_SITE_OPERATOR_NAME` | none | The organisation that runs the server, as it should appear in the policy (for example its registered legal name). |
| `PUBLIC_SITE_CONTACT_EMAIL` | none | The address for support, privacy requests, reports and deletion requests. A value that is not a plain email address is ignored. |
| `PUBLIC_SITE_JURISDICTION` | none | Whose law governs the terms, for example `England and Wales`. |
| `PUBLIC_SITE_POSTAL_ADDRESS` | none | Optional; printed only when set. |

When an operator fact is missing, the pages say so in plain words ("not
configured on this server yet") and describe the operator as "the
organisation that runs this server"; they never invent a name or address.

### With the setting off

`/privacy`, `/terms`, `/contact` and `/delete-account` answer at their own
URLs even with `PUBLIC_SITE_ENABLED` off: they hold no data and sit behind
whatever already guards the site, so they weaken nothing, and the sign-up
page links to them. They carry `noindex` until the setting is on. The root
changes only when the setting is on.

### Clearing the draft marker

The legal text is a draft until the owner approves it and counsel has
reviewed it. Once both have, set `PUBLIC_SITE_LEGAL_DRAFT=false` and restart
the frontend. Change the text first if review asks for changes; the pages'
sources are listed above.

## How the root decides

With the setting on, the root page checks only whether the request carries
the API's session cookie (`mike-session`, or `__Host-mike-session` over
HTTPS, possibly split into numbered parts; `backend/src/lib/authSession.ts`).
With one, it redirects to the app, which checks the session as before; a
stale cookie therefore ends at the sign-in page, as it does today. Without
one, it shows the landing page. It never asks whether an account exists.

## A site password in front of everything

On this repository's staging (`choir-ip.com`) the whole site sits behind a
shared password enforced outside the app: Caddy asks a small gate service
before every request (`infra/node-a/gate.nix`, `infra/node-a/gate/gate.py`),
and only `/__gate`, `/robots.txt`, `/api/health` and `/gotrue/health` are let
through (`infra/node-a/staging.nix`, the `@gated` matcher). Staging's
`/robots.txt` also disallows everything. Turning `PUBLIC_SITE_ENABLED` on does
not change that: visitors still see the password page first.

To expose the public pages there, the operator would have to, in
`infra/node-a/staging.nix`:

1. add `/` (exactly), `/privacy`, `/terms`, `/contact`, `/delete-account`,
   and what those pages load (`/_next/*`, `/icon.svg`, `/favicon.ico`) to
   the paths the `@gated` matcher excludes;
2. decide whether `/login` and the API's session check (`/api/auth/*`) are
   also opened, so that the landing page's sign-in link works for someone
   without the gate cookie; otherwise the link leads to the password page;
3. serve a `/robots.txt` that allows the public pages, if they should be
   found by search engines;
4. set `PUBLIC_SITE_ENABLED=true` and the operator facts in the staging
   secrets, and restart the frontend.

None of this is done; each step is the owner's decision. Opening the root and
the sign-in page removes the shared password as a layer in front of the app
for those paths, so the app's own sign-in becomes the only gate there.

## Before turning it on

- The owner approves the copy and counsel reviews the legal text, then the
  draft marker is cleared.
- The operator facts are set.
- **Sign-up.** The landing page says accounts come from the operator, but
  GoTrue's sign-up is open by default (`GOTRUE_DISABLE_SIGNUP=false` in
  `docker-compose.yml` and on staging) and `/signup` is reachable. Set
  `GOTRUE_DISABLE_SIGNUP=true` once the operator's own accounts exist, so the
  page is true.
- **Error reports.** Reports go to the maintainers' Sentry unless
  `SENTRY_DISABLED=true` or the operator's own DSN is set
  ([observability.md](observability.md)). The Privacy Policy says reports can
  be turned off and tells readers to ask the operator; decide which applies.
- The final domain ([app-store-readiness.md](app-store-readiness.md)).
