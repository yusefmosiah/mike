import { NextResponse, type NextRequest } from "next/server";
import { readPublicSiteConfig, rootDestination } from "@/app/lib/publicSite";

// Runs only for `/` (the matcher below). With the public pages off, the
// default, it answers 307 to /assistant before anything renders, as a plain
// server redirect; the app then sends a signed-out visitor to sign in, as it
// always has. With PUBLIC_SITE_ENABLED=true a visitor without a session
// cookie goes on to the landing page (app/page.tsx). Settings are read at
// request time: proxy runs on Node.js (docs/public-pages.md).
export function proxy(request: NextRequest) {
    const config = readPublicSiteConfig();
    const names = request.cookies.getAll().map((cookie) => cookie.name);
    if (rootDestination(config, names) === "landing") return NextResponse.next();
    // Built from the request's own URL: Next requires an absolute URL here,
    // and turns a same-origin one back into a relative Location when it
    // answers, so the container's own address never reaches the visitor.
    const target = request.nextUrl.clone();
    target.pathname = "/assistant";
    target.search = "";
    const response = NextResponse.redirect(target, 307);
    response.headers.set("Cache-Control", "no-store");
    return response;
}

export const config = {
    matcher: "/",
};
