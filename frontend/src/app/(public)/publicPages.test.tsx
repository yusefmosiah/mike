import { render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("next/server", () => ({ connection: async () => {} }));

import PrivacyPage, { generateMetadata as privacyMetadata } from "./privacy/page";
import TermsPage from "./terms/page";
import ContactPage from "./contact/page";
import DeleteAccountPage from "./delete-account/page";
import PublicLayout from "./layout";

const PAGES = {
    privacy: PrivacyPage,
    terms: TermsPage,
    contact: ContactPage,
    "delete-account": DeleteAccountPage,
} as const;
const LEGAL = ["privacy", "terms", "delete-account"] as const;

async function renderPage(name: keyof typeof PAGES) {
    const Page = PAGES[name];
    return render(<PublicLayout>{await Page()}</PublicLayout>);
}

describe("the public pages", () => {
    beforeEach(() => {
        vi.stubGlobal("fetch", vi.fn(() => Promise.reject(new Error("no network in this test"))));
    });
    afterEach(() => {
        vi.unstubAllEnvs();
        vi.unstubAllGlobals();
    });

    it.each(Object.keys(PAGES) as (keyof typeof PAGES)[])(
        "%s renders without a session or a request",
        async (name) => {
            await renderPage(name);
            expect(screen.getByRole("heading", { level: 1 })).toBeTruthy();
            const nav = screen.getByRole("navigation", { name: "Site" });
            for (const label of ["Privacy", "Terms", "Contact", "Delete your account"]) {
                expect(within(nav).getByRole("link", { name: label })).toBeTruthy();
            }
            expect(fetch).not.toHaveBeenCalled();
        },
    );

    it.each(LEGAL)("%s is marked as a draft by default", async (name) => {
        await renderPage(name);
        expect(screen.getByTestId("legal-draft-notice").textContent).toContain(
            "Draft — not yet reviewed",
        );
    });

    it.each(LEGAL)("%s drops the draft line when the operator clears it", async (name) => {
        vi.stubEnv("PUBLIC_SITE_LEGAL_DRAFT", "false");
        await renderPage(name);
        expect(screen.queryByTestId("legal-draft-notice")).toBeNull();
    });

    it.each(Object.keys(PAGES) as (keyof typeof PAGES)[])(
        "%s says plainly when the operator's contact is not configured",
        async (name) => {
            await renderPage(name);
            expect(screen.getAllByTestId("missing-contact").length).toBeGreaterThan(0);
            expect(document.querySelector('a[href^="mailto:"]')).toBeNull();
            expect(document.body.textContent).toContain("the organisation that runs this server");
        },
    );

    it.each(Object.keys(PAGES) as (keyof typeof PAGES)[])(
        "%s uses the configured operator facts",
        async (name) => {
            vi.stubEnv("PUBLIC_SITE_OPERATOR_NAME", "Example Firm LLP");
            vi.stubEnv("PUBLIC_SITE_CONTACT_EMAIL", "privacy@example.com");
            vi.stubEnv("PUBLIC_SITE_JURISDICTION", "England and Wales");
            await renderPage(name);
            expect(screen.queryByTestId("missing-contact")).toBeNull();
            const mail = document.querySelector('a[href^="mailto:privacy@example.com"]');
            expect(mail?.textContent).toBe("privacy@example.com");
            expect(document.body.textContent).toContain("Example Firm LLP");
        },
    );

    it("prints the jurisdiction in the terms, or says it is missing", async () => {
        await renderPage("terms");
        expect(document.body.textContent).toContain("a jurisdiction not configured");
        document.body.innerHTML = "";
        vi.stubEnv("PUBLIC_SITE_JURISDICTION", "England and Wales");
        await renderPage("terms");
        expect(document.body.textContent).toContain("governed by the law of England and Wales");
    });

    it("keeps the deletion page's limits in view", async () => {
        await renderPage("delete-account");
        const text = document.body.textContent ?? "";
        expect(text).toContain("None of this can be recalled");
        expect(text).toContain("can technically reactivate an erased account");
        expect(text).toContain("Settings");
    });

    it("is not indexed until the pages are turned on", async () => {
        expect((await privacyMetadata()).robots).toEqual({ index: false, follow: false });
        vi.stubEnv("PUBLIC_SITE_ENABLED", "true");
        expect((await privacyMetadata()).robots).toEqual({ index: true, follow: true });
    });
});
