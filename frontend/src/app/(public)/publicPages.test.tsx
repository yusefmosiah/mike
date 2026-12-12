import { render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { connection, pathname } = vi.hoisted(() => ({
    connection: vi.fn(async () => {}),
    pathname: { value: "/privacy" },
}));
vi.mock("next/server", () => ({ connection }));
vi.mock("next/navigation", () => ({
    usePathname: () => pathname.value,
    redirect: (to: string) => {
        throw new Error(`NEXT_REDIRECT ${to}`);
    },
}));
vi.mock("next/headers", () => ({ cookies: async () => ({ getAll: () => [] }) }));

import PrivacyPage, { generateMetadata as privacyMetadata } from "./privacy/page";
import TermsPage, { generateMetadata as termsMetadata } from "./terms/page";
import ContactPage, { generateMetadata as contactMetadata } from "./contact/page";
import DeleteAccountPage, {
    generateMetadata as deleteMetadata,
} from "./delete-account/page";
import PublicLayout from "./layout";
import RootPage from "../page";
import {
    NOT_CONFIGURED_VALUE,
    OperatorFactsList,
} from "@/app/components/public/PublicPage";
import { LEGAL_TEXT_UPDATED } from "@/app/lib/publicSite";

const PAGES = {
    privacy: [PrivacyPage, privacyMetadata],
    terms: [TermsPage, termsMetadata],
    contact: [ContactPage, contactMetadata],
    "delete-account": [DeleteAccountPage, deleteMetadata],
} as const;
type PageName = keyof typeof PAGES;
const NAMES = Object.keys(PAGES) as PageName[];
const LEGAL = ["privacy", "terms", "delete-account"] as const;

const FACTS = {
    PUBLIC_SITE_OPERATOR_NAME: "Example Firm LLP",
    PUBLIC_SITE_CONTACT_EMAIL: "privacy@example.com",
    PUBLIC_SITE_JURISDICTION: "England and Wales",
};

async function renderPage(name: PageName) {
    pathname.value = `/${name}`;
    const Page = PAGES[name][0];
    return render(<PublicLayout>{await Page()}</PublicLayout>);
}

function stubFacts() {
    for (const [key, value] of Object.entries(FACTS)) vi.stubEnv(key, value);
}

const BLOCKS = new Set(["P", "LI", "DT", "DD", "H1", "H2", "H3", "DIV", "SECTION", "ARTICLE", "UL", "DL", "NAV", "HEADER", "FOOTER", "MAIN"]);

/**
 * The page's text as a reader sees it: a line break between block elements
 * (headings, paragraphs, list items, facts), nothing between inline ones, so
 * a word glued to an inserted value shows up as one run of letters.
 */
function readableText(node: Node = document.body): string {
    if (node.nodeType === Node.TEXT_NODE) return node.textContent ?? "";
    const inner = Array.from(node.childNodes).map((child) => readableText(child)).join("");
    return BLOCKS.has((node as Element).tagName) ? `\n${inner}\n` : inner;
}

/** One sentence (or block, for headings and list items) per entry. */
function sentences(): string[] {
    return readableText()
        .split(/\n+/)
        .flatMap((block) => block.replace(/\s+/g, " ").split(/(?<=[.!?])\s+/))
        .map((sentence) => sentence.trim())
        .filter(Boolean);
}

describe("the public pages", () => {
    beforeEach(() => {
        connection.mockClear();
        document.body.innerHTML = "";
        vi.stubGlobal("fetch", vi.fn(() => Promise.reject(new Error("no network in this test"))));
    });
    afterEach(() => {
        vi.unstubAllEnvs();
        vi.unstubAllGlobals();
    });

    it.each(NAMES)("%s renders per request, without a session or a request", async (name) => {
        await renderPage(name);
        expect(connection).toHaveBeenCalledTimes(1);
        await PAGES[name][1]();
        expect(connection).toHaveBeenCalledTimes(2);
        expect(screen.getByRole("heading", { level: 1 })).toBeTruthy();
        const nav = screen.getByRole("navigation", { name: "Site" });
        for (const label of ["Privacy", "Terms", "Contact", "Delete your account"]) {
            expect(within(nav).getByRole("link", { name: label })).toBeTruthy();
        }
        expect(fetch).not.toHaveBeenCalled();
    });

    it.each(NAMES)("%s marks itself as the current page in the footer", async (name) => {
        await renderPage(name);
        const nav = screen.getByRole("navigation", { name: "Site" });
        const current = within(nav)
            .getAllByRole("link")
            .filter((link) => link.getAttribute("aria-current") === "page");
        expect(current.map((link) => link.getAttribute("href"))).toEqual([`/${name}`]);
    });

    it.each(LEGAL)("%s is marked as a draft by default, with its date", async (name) => {
        await renderPage(name);
        expect(screen.getByTestId("legal-draft-notice").textContent).toContain(
            "Draft — not yet reviewed",
        );
        expect(document.body.textContent).toContain(`Last updated ${LEGAL_TEXT_UPDATED}`);
    });

    it.each(LEGAL)("%s drops the draft line when the operator clears it", async (name) => {
        vi.stubEnv("PUBLIC_SITE_LEGAL_DRAFT", "false");
        await renderPage(name);
        expect(screen.queryByTestId("legal-draft-notice")).toBeNull();
    });

    it.each(NAMES)("%s says plainly when the operator's contact is not configured", async (name) => {
        await renderPage(name);
        expect(document.querySelector('a[href^="mailto:"]')).toBeNull();
        expect(document.body.textContent).toMatch(/not configured on this server yet/i);
        expect(document.body.textContent).toContain("the organisation that runs this server");
    });

    it.each(NAMES)("%s uses the configured operator facts", async (name) => {
        stubFacts();
        await renderPage(name);
        expect(screen.queryByTestId("missing-contact")).toBeNull();
        const mail = document.querySelector('a[href^="mailto:privacy@example.com"]');
        expect(mail?.textContent).toBe("privacy@example.com");
        expect(document.body.textContent).toContain("Example Firm LLP");
    });

    // A JSX line break next to {who} drops the space ("…this serversets.").
    describe.each([
        ["without operator facts", false, ["the organisation that runs this server", "The organisation that runs this server"]],
        ["with operator facts", true, ["Example Firm LLP"]],
    ] as const)("%s", (_label, withFacts, phrases) => {
        it.each([...NAMES, "root" as const])("%s never glues a word to the operator's name", async (name) => {
            if (withFacts) stubFacts();
            if (name === "root") {
                vi.stubEnv("PUBLIC_SITE_ENABLED", "true");
                vi.stubEnv("GOTRUE_DISABLE_SIGNUP", "true");
                render(await RootPage());
            } else {
                await renderPage(name);
            }
            const text = readableText().replace(/[ \t]+/g, " ");
            for (const phrase of phrases) {
                const escaped = phrase.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
                const glued = new RegExp(`[A-Za-z0-9]${escaped}|${escaped}(?!'s)[A-Za-z0-9]`);
                expect(text).not.toMatch(glued);
            }
        });
    });

    it("prints the jurisdiction in the terms, or says it is missing", async () => {
        await renderPage("terms");
        expect(document.body.textContent).toContain("a jurisdiction not configured");
        document.body.innerHTML = "";
        vi.stubEnv("PUBLIC_SITE_JURISDICTION", "England and Wales");
        await renderPage("terms");
        expect(document.body.textContent).toContain("governed by the law of England and Wales");
    });

    it("never says sign-up is closed in the terms", async () => {
        await renderPage("terms");
        const text = (document.body.textContent ?? "").replace(/\s+/g, " ");
        expect(text).not.toMatch(/not a public service|given out by|has given access/i);
        expect(text).toContain("By creating an account or signing in you agree to them.");
        expect(text).toContain(
            "Accounts are for the people the organisation that runs this server serves. The organisation that runs this server may close accounts it did not intend to create.",
        );
    });

    it("states where error reports go", async () => {
        await renderPage("privacy");
        const text = (document.body.textContent ?? "").replace(/\s+/g, " ");
        expect(text).toContain(
            "unless the organisation that runs this server has turned it off, they do receive error reports",
        );
        expect(text).toContain(
            "Unless the organisation that runs this server has turned this off or chosen its own service, the browser app, the server and the Word add-in send error reports to the software makers' account at Sentry, a service in the United States.",
        );
        expect(text).toContain("Sentry sees the network address that sent them");
        expect(text).toContain("Error reports, unless turned off, go to the United States.");
    });

    it("names the other hosts a person's device contacts", async () => {
        await renderPage("privacy");
        const text = (document.body.textContent ?? "").replace(/\s+/g, " ");
        for (const host of ["Hugging Face", "jsDelivr", "unpkg", "Google Fonts", "Office library"]) {
            expect(text).toContain(host);
        }
        expect(text).toContain("Signing in sets a session cookie (stored in several parts when long)");
        expect(text).toContain("Opening a password-protected published page sets a short-lived cookie for that page.");
    });

    it("has the sections a reviewer expects in the privacy policy", async () => {
        await renderPage("privacy");
        const headings = screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent);
        for (const heading of [
            "What this server keeps, and why",
            "Transfers to other countries",
            "Security",
            "Children",
            "Changes to this policy",
        ]) {
            expect(headings).toContain(heading);
        }
    });

    it("keeps the deletion page's limits in view, and its retention fact", async () => {
        await renderPage("delete-account");
        const text = document.body.textContent ?? "";
        expect(text).toContain("None of this can be recalled");
        expect(text).toContain("can technically reactivate an erased account");
        expect(text).toContain("Settings");
        expect(screen.getByTestId("retention").textContent).toBe(
            "How long backups and logs are kept is not configured on this server yet.",
        );
        document.body.innerHTML = "";
        vi.stubEnv("PUBLIC_SITE_RETENTION", "Backups are kept for 35 days.");
        await renderPage("delete-account");
        expect(screen.getByTestId("retention").textContent).toBe("Backups are kept for 35 days.");
    });

    // Chat between people is not shipped: every sentence about it is
    // conditional. Sentences about the assistant's chats are not about it.
    it.each(NAMES)("%s states chat between people only conditionally", async (name) => {
        await renderPage(name);
        const offenders = sentences().filter(
            (sentence) =>
                /\b(chat|messages?)\b/i.test(sentence) &&
                !/assistant/i.test(sentence) &&
                !/where chat( between people)? is turned on/i.test(sentence) &&
                !ALLOWED_CHAT_SENTENCES.some((allowed) => sentence.startsWith(allowed)),
        );
        expect(offenders).toEqual([]);
    });

    it("is not indexed until the pages are turned on", async () => {
        expect((await privacyMetadata()).robots).toEqual({ index: false, follow: false });
        vi.stubEnv("PUBLIC_SITE_ENABLED", "true");
        expect((await privacyMetadata()).robots).toEqual({ index: true, follow: true });
    });
});

// Sentences that mention chat or messages and are not a present-tense claim
// about chat between people, each with why. Anything new must be conditional
// or be added here with a reason.
const ALLOWED_CHAT_SENTENCES = [
    "Chat between people", // a heading; the section's sentences are each conditional
    "They stay on the recipients", // continues the conditional bullet before it
    "This server also keeps the encrypted messages", // same bullet
    "None of this can be recalled", // same bullet
    "The people who make the software do not receive your documents or messages", // a negative claim
    "The app also keeps unsent message drafts", // the assistant's composer
    "Document text, messages, email addresses", // what error reports strip
    "Messages you sent to other people stay on their devices", // true of any message, sent or not; deletion summary
    "Encrypted messages already delivered stay on", // the reviewer's prescribed reporting text; true whenever any exist
    "Records of activity: an audit log of chats", // the assistant's chats
    "Deleting your account removes your account, documents, memory and the app's chat records", // the assistant's chats
    "who is in which conversation", // a list under a conditional sentence
    "each account", // same list
    "conversation names", // same list
    "chat addresses", // same list
    "The operator of this chat server", // second sentence of the conditional paragraph
];

describe("OperatorFactsList", () => {
    it("prints exactly the not-configured text for every missing fact, and nothing invented", () => {
        render(<OperatorFactsList operator={{}} />);
        for (const term of ["Operator", "Contact", "Governing law", "Postal address"]) {
            expect(screen.getByTestId(`operator-fact-${term}`).textContent).toBe(NOT_CONFIGURED_VALUE);
        }
    });

    it("prints each configured fact as given", () => {
        render(
            <OperatorFactsList
                operator={{
                    name: "Example Firm LLP",
                    contactEmail: "privacy@example.com",
                    jurisdiction: "England and Wales",
                    postalAddress: "1 Example Street",
                }}
            />,
        );
        expect(screen.getByTestId("operator-fact-Operator").textContent).toBe("Example Firm LLP");
        expect(screen.getByTestId("operator-fact-Contact").textContent).toBe("privacy@example.com");
        expect(screen.getByTestId("operator-fact-Governing law").textContent).toBe("England and Wales");
        expect(screen.getByTestId("operator-fact-Postal address").textContent).toBe("1 Example Street");
    });
});
