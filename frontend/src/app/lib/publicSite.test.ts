import { describe, expect, it } from "vitest";
import {
    hasSessionCookie,
    publicPageMetadata,
    publicRobots,
    readPublicSiteConfig,
} from "./publicSite";

describe("readPublicSiteConfig", () => {
    it("is off, marked draft, and has no operator facts by default", () => {
        expect(readPublicSiteConfig({})).toEqual({
            enabled: false,
            legalDraft: true,
            operator: {
                name: undefined,
                contactEmail: undefined,
                jurisdiction: undefined,
                postalAddress: undefined,
            },
        });
    });

    it("turns on only for an explicit true", () => {
        expect(readPublicSiteConfig({ PUBLIC_SITE_ENABLED: "true" }).enabled).toBe(true);
        expect(readPublicSiteConfig({ PUBLIC_SITE_ENABLED: " TRUE " }).enabled).toBe(true);
        for (const value of ["", "1", "yes", "false", "on"]) {
            expect(readPublicSiteConfig({ PUBLIC_SITE_ENABLED: value }).enabled).toBe(false);
        }
    });

    it("clears the draft line only for an explicit false", () => {
        expect(readPublicSiteConfig({ PUBLIC_SITE_LEGAL_DRAFT: "false" }).legalDraft).toBe(false);
        for (const value of ["", "0", "no", "true", "off"]) {
            expect(readPublicSiteConfig({ PUBLIC_SITE_LEGAL_DRAFT: value }).legalDraft).toBe(true);
        }
    });

    it("reads the operator facts and drops an address that is not one", () => {
        const config = readPublicSiteConfig({
            PUBLIC_SITE_OPERATOR_NAME: "  Example   Firm LLP ",
            PUBLIC_SITE_CONTACT_EMAIL: "privacy@example.com",
            PUBLIC_SITE_JURISDICTION: "England and Wales",
            PUBLIC_SITE_POSTAL_ADDRESS: "1 Example Street, London",
        });
        expect(config.operator).toEqual({
            name: "Example Firm LLP",
            contactEmail: "privacy@example.com",
            jurisdiction: "England and Wales",
            postalAddress: "1 Example Street, London",
        });
        for (const bad of ["not an address", "a@b", "<x@example.com>", "a b@example.com"]) {
            expect(
                readPublicSiteConfig({ PUBLIC_SITE_CONTACT_EMAIL: bad }).operator.contactEmail,
            ).toBeUndefined();
        }
    });

    it("treats an absurdly long value as missing", () => {
        expect(
            readPublicSiteConfig({ PUBLIC_SITE_OPERATOR_NAME: "x".repeat(201) }).operator.name,
        ).toBeUndefined();
    });
});

describe("hasSessionCookie", () => {
    it("recognises the API's session cookie in each of its forms", () => {
        expect(hasSessionCookie(["mike-session"])).toBe(true);
        expect(hasSessionCookie(["__Host-mike-session"])).toBe(true);
        expect(hasSessionCookie(["other", "__Host-mike-session.0"])).toBe(true);
    });

    it("ignores other cookies, including the sign-in flow's verifier", () => {
        expect(hasSessionCookie([])).toBe(false);
        expect(hasSessionCookie(["mike-session-code-verifier"])).toBe(false);
        expect(hasSessionCookie(["mike_gate", "theme"])).toBe(false);
    });
});

describe("robots", () => {
    it("asks search engines to stay away until the pages are turned on", () => {
        expect(publicRobots(readPublicSiteConfig({}))).toEqual({ index: false, follow: false });
        expect(publicRobots(readPublicSiteConfig({ PUBLIC_SITE_ENABLED: "true" }))).toEqual({
            index: true,
            follow: true,
        });
        expect(publicPageMetadata(readPublicSiteConfig({}), "Terms", "d").robots).toEqual({
            index: false,
            follow: false,
        });
    });
});
