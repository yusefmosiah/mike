import type { Metadata } from "next";
import { brand } from "@/app/lib/brand";

/**
 * The public pages' settings (docs/public-pages.md), read from the Next
 * server's environment at request time, so one image serves an install with
 * the pages on and one with them off. Every page that reads this calls
 * `connection()` first, otherwise Next would read the variables once at build
 * time.
 *
 * Nothing here is a secret and nothing is sent to the browser except what a
 * page prints.
 */

export interface OperatorFacts {
    /** The organisation that runs this server and answers for it. */
    name?: string;
    /** Where people write about privacy, support and deletion. */
    contactEmail?: string;
    /** Whose law governs the terms, for example "England and Wales". */
    jurisdiction?: string;
    /** A postal address, when the operator chooses to publish one. */
    postalAddress?: string;
}

export interface PublicSiteConfig {
    /** `PUBLIC_SITE_ENABLED=true`: the landing page replaces the root redirect for signed-out visitors, and the pages may be indexed. */
    enabled: boolean;
    /** The legal pages carry the "Draft — not yet reviewed" line until `PUBLIC_SITE_LEGAL_DRAFT=false`. */
    legalDraft: boolean;
    operator: OperatorFacts;
}

export const PUBLIC_SITE_ENV = {
    enabled: "PUBLIC_SITE_ENABLED",
    legalDraft: "PUBLIC_SITE_LEGAL_DRAFT",
    operatorName: "PUBLIC_SITE_OPERATOR_NAME",
    contactEmail: "PUBLIC_SITE_CONTACT_EMAIL",
    jurisdiction: "PUBLIC_SITE_JURISDICTION",
    postalAddress: "PUBLIC_SITE_POSTAL_ADDRESS",
} as const;

type Env = Record<string, string | undefined>;

function text(env: Env, key: string, max = 300): string | undefined {
    const value = env[key]?.trim().replace(/\s+/g, " ");
    if (!value) return undefined;
    return value.length > max ? undefined : value;
}

// A plain address only: anything else would print as a broken mailto link,
// so the pages say the contact is not configured instead.
const EMAIL = /^[^\s@<>"]+@[^\s@<>"]+\.[^\s@<>"]+$/;

export function readPublicSiteConfig(env: Env = process.env): PublicSiteConfig {
    const email = text(env, PUBLIC_SITE_ENV.contactEmail, 254);
    return {
        enabled: env[PUBLIC_SITE_ENV.enabled]?.trim().toLowerCase() === "true",
        // Fail toward the draft line: only an explicit "false" clears it.
        legalDraft:
            env[PUBLIC_SITE_ENV.legalDraft]?.trim().toLowerCase() !== "false",
        operator: {
            name: text(env, PUBLIC_SITE_ENV.operatorName, 200),
            contactEmail: email && EMAIL.test(email) ? email : undefined,
            jurisdiction: text(env, PUBLIC_SITE_ENV.jurisdiction, 200),
            postalAddress: text(env, PUBLIC_SITE_ENV.postalAddress, 500),
        },
    };
}

/**
 * The API's session cookie: `mike-session`, or `__Host-mike-session` over
 * HTTPS, split into `.0`, `.1`, ... when long (backend/src/lib/authSession.ts).
 * Only its presence is read here; the app checks it on arrival, and a stale
 * one ends at the sign-in page as it does today.
 */
const SESSION_COOKIE = /^(?:__Host-)?mike-session(?:\.\d+)?$/;

export function hasSessionCookie(names: Iterable<string>): boolean {
    for (const name of names) if (SESSION_COOKIE.test(name)) return true;
    return false;
}

/** Index the public pages only when the operator has turned them on. */
export function publicRobots(config: PublicSiteConfig) {
    return config.enabled
        ? { index: true, follow: true }
        : { index: false, follow: false };
}

/** A public page's metadata: its own title, indexable only when turned on. */
export function publicPageMetadata(
    config: PublicSiteConfig,
    title: string,
    description: string,
): Metadata {
    return {
        title: `${title} · ${brand.name}`,
        description,
        robots: publicRobots(config),
    };
}
