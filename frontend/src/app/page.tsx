// A server component that runs once per request: the React Compiler's
// memoisation buys nothing here, and opting out lets the tests call it.
"use no memo";

import type { Metadata } from "next";
import { cookies } from "next/headers";
import { redirect } from "next/navigation";
import { connection } from "next/server";
import { brand } from "@/app/lib/brand";
import { LandingPage } from "@/app/components/public/LandingPage";
import {
    hasSessionCookie,
    publicRobots,
    readPublicSiteConfig,
} from "@/app/lib/publicSite";

// The site root. With the public pages off (the default) it sends everyone to
// the app, as it always has; the app sends signed-out visitors to sign in.
// With PUBLIC_SITE_ENABLED=true, a visitor without a session sees the landing
// page instead (docs/public-pages.md).

export async function generateMetadata(): Promise<Metadata> {
    await connection();
    const config = readPublicSiteConfig();
    return {
        title: brand.title,
        description: brand.description,
        robots: publicRobots(config),
    };
}

export default async function RootPage() {
    await connection();
    const config = readPublicSiteConfig();
    if (!config.enabled) redirect("/assistant");
    const jar = await cookies();
    if (hasSessionCookie(jar.getAll().map((cookie) => cookie.name))) {
        redirect("/assistant");
    }
    return <LandingPage operator={config.operator} />;
}
