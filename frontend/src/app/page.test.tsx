import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { redirect, cookieNames, connection } = vi.hoisted(() => ({
    redirect: vi.fn((to: string) => {
        throw new Error(`NEXT_REDIRECT ${to}`);
    }),
    cookieNames: { value: [] as string[] },
    connection: vi.fn(async () => {}),
}));

vi.mock("next/navigation", () => ({ redirect }));
vi.mock("next/server", () => ({ connection }));
vi.mock("next/headers", () => ({
    cookies: async () => ({
        getAll: () => cookieNames.value.map((name) => ({ name, value: "x" })),
    }),
}));

import RootPage, { generateMetadata } from "./page";

describe("the site root", () => {
    beforeEach(() => {
        redirect.mockClear();
        cookieNames.value = [];
        vi.stubGlobal("fetch", vi.fn(() => Promise.reject(new Error("no network in this test"))));
    });
    afterEach(() => {
        vi.unstubAllEnvs();
        vi.unstubAllGlobals();
    });

    it("sends everyone to the app when the public pages are off (the default)", async () => {
        await expect(RootPage()).rejects.toThrow("NEXT_REDIRECT /assistant");
        expect(redirect).toHaveBeenCalledWith("/assistant");
    });

    it("still sends everyone to the app with any value other than true", async () => {
        vi.stubEnv("PUBLIC_SITE_ENABLED", "1");
        await expect(RootPage()).rejects.toThrow("NEXT_REDIRECT /assistant");
    });

    it("shows a signed-out visitor the landing page when turned on", async () => {
        vi.stubEnv("PUBLIC_SITE_ENABLED", "true");
        vi.stubEnv("PUBLIC_SITE_OPERATOR_NAME", "Example Firm LLP");
        render(await RootPage());
        expect(redirect).not.toHaveBeenCalled();
        expect(screen.getAllByRole("link", { name: "Sign in" }).length).toBeGreaterThan(0);
        expect(screen.getAllByText(/run by Example Firm LLP/).length).toBeGreaterThan(0);
        expect(screen.queryByRole("link", { name: /sign up/i })).toBeNull();
        expect(fetch).not.toHaveBeenCalled();
    });

    it("sends a visitor with a session to the app when turned on", async () => {
        vi.stubEnv("PUBLIC_SITE_ENABLED", "true");
        cookieNames.value = ["__Host-mike-session"];
        await expect(RootPage()).rejects.toThrow("NEXT_REDIRECT /assistant");
    });

    it("is indexable only when turned on", async () => {
        expect((await generateMetadata()).robots).toEqual({ index: false, follow: false });
        vi.stubEnv("PUBLIC_SITE_ENABLED", "true");
        expect((await generateMetadata()).robots).toEqual({ index: true, follow: true });
    });
});
