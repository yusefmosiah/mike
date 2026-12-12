import { NextRequest } from "next/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { config, proxy } from "./proxy";

function request(cookie?: string) {
    return new NextRequest("http://internal-host:3000/?next=elsewhere", {
        headers: cookie ? { cookie } : {},
    });
}

describe("the root proxy", () => {
    afterEach(() => vi.unstubAllEnvs());

    it("runs for the root only", () => {
        expect(config.matcher).toBe("/");
    });

    it("answers 307 to /assistant when the public pages are off (the default)", () => {
        for (const cookie of [undefined, "__Host-mike-session=x"]) {
            const response = proxy(request(cookie));
            expect(response.status).toBe(307);
            // Same origin as the request; Next relativizes it when it answers.
            const location = new URL(response.headers.get("location") ?? "");
            expect(location.origin).toBe("http://internal-host:3000");
            expect(location.pathname + location.search).toBe("/assistant");
            expect(response.headers.get("x-middleware-next")).toBeNull();
        }
    });

    it("lets a visitor without a session through to the landing page when on", () => {
        vi.stubEnv("PUBLIC_SITE_ENABLED", "true");
        const response = proxy(request("theme=dark"));
        expect(response.headers.get("x-middleware-next")).toBe("1");
        expect(response.headers.get("location")).toBeNull();
    });

    it("sends a visitor with a session to the app when on", () => {
        vi.stubEnv("PUBLIC_SITE_ENABLED", "true");
        const response = proxy(request("mike-session.0=a; mike-session.1=b"));
        expect(response.status).toBe(307);
        expect(new URL(response.headers.get("location") ?? "").pathname).toBe("/assistant");
    });
});
