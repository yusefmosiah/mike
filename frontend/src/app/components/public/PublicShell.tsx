import Link from "next/link";
import type { ReactNode } from "react";
import { brand } from "@/app/lib/brand";
import { MikeIcon } from "@/app/components/chat/mike-icon";
import { pillButtonUIClassName } from "@/shared/ui/PillButtonUI.styles";
import { cn } from "@/app/lib/utils";

/** The public pages' routes, in the order the footer lists them. */
export const PUBLIC_PAGES = [
    { href: "/privacy", label: "Privacy" },
    { href: "/terms", label: "Terms" },
    { href: "/contact", label: "Contact" },
    { href: "/delete-account", label: "Delete your account" },
] as const;

const FOCUS_RING =
    "rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500/40 focus-visible:ring-offset-2";

/** An inline link in the pages' body text. */
export const publicLinkClassName = cn(
    "text-blue-600 underline-offset-2 hover:underline [overflow-wrap:anywhere]",
    FOCUS_RING,
);

/**
 * The frame every public page shares: the name and a way to sign in at the
 * top, the other pages at the bottom. Server-rendered, no session needed.
 */
export function PublicShell({ children }: { children: ReactNode }) {
    return (
        <div className="flex min-h-dvh flex-col bg-app-background text-gray-900">
            <header className="mx-auto flex w-full max-w-3xl flex-wrap items-center justify-between gap-3 px-4 pt-[calc(env(safe-area-inset-top,0px)+1.25rem)] pb-4 sm:px-6">
                <Link
                    href="/"
                    className={cn(
                        "flex items-center gap-1.5 text-2xl font-light font-serif transition-opacity hover:opacity-80",
                        FOCUS_RING,
                    )}
                >
                    <span
                        aria-hidden="true"
                        className="inline-flex shrink-0 items-center leading-none"
                    >
                        <MikeIcon size={22} />
                    </span>
                    <span>{brand.name}</span>
                </Link>
                <Link
                    href="/login"
                    className={pillButtonUIClassName({
                        tone: "white",
                        size: "sm",
                    })}
                >
                    Sign in
                </Link>
            </header>
            <main className="mx-auto w-full max-w-3xl flex-1 px-4 pb-12 sm:px-6">
                {children}
            </main>
            <footer className="mx-auto w-full max-w-3xl px-4 pb-[calc(env(safe-area-inset-bottom,0px)+1.5rem)] sm:px-6">
                <nav aria-label="Site">
                    <ul className="flex flex-wrap gap-x-5 gap-y-2 text-xs text-gray-500">
                        {PUBLIC_PAGES.map((page) => (
                            <li key={page.href}>
                                <Link
                                    href={page.href}
                                    className={cn(
                                        "transition-colors hover:text-gray-950",
                                        FOCUS_RING,
                                    )}
                                >
                                    {page.label}
                                </Link>
                            </li>
                        ))}
                    </ul>
                </nav>
            </footer>
        </div>
    );
}
