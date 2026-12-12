// A server component that runs once per request: the React Compiler's
// memoisation buys nothing here, and opting out lets the tests call it.
"use no memo";

import type { Metadata } from "next";
import Link from "next/link";
import { connection } from "next/server";
import {
    BulletList,
    ContactAddress,
    OperatorFactsList,
    PublicPage,
    PublicSection,
    operatorLabel,
} from "@/app/components/public/PublicPage";
import { publicLinkClassName } from "@/app/components/public/PublicShell";
import { publicPageMetadata, readPublicSiteConfig } from "@/app/lib/publicSite";

// Draft text, derived from docs/privacy-inventory.md and
// docs/deletion-policy.md. Change those first, then this page.

export async function generateMetadata(): Promise<Metadata> {
    await connection();
    return publicPageMetadata(
        readPublicSiteConfig(),
        "Privacy Policy",
        "What this server collects, where it goes, and how to have it deleted.",
    );
}

export default async function PrivacyPage() {
    await connection();
    const { operator, legalDraft } = readPublicSiteConfig();
    const who = operatorLabel(operator);

    return (
        <PublicPage
            title="Privacy Policy"
            draft={legalDraft}
            intro={
                <p>
                    This server is run by {who}, which decides how it is
                    configured and is responsible for the personal data it
                    holds. The software is self-hosted: there is no central
                    service behind it, and the people who make the software do
                    not receive your documents or messages.
                </p>
            }
        >
            <PublicSection title="Who is responsible">
                <OperatorFactsList operator={operator} />
            </PublicSection>

            <PublicSection title="What this server keeps">
                <BulletList>
                    <li>
                        Your account: email address, password (stored as a
                        hash), any second sign-in factor, your sessions, and a
                        record of changes to your sign-in details.
                    </li>
                    <li>
                        Your profile: display name and the organisation and
                        role details you enter.
                    </li>
                    <li>
                        What you put in: uploaded documents and their text,
                        generated documents, chats with the assistant, notes
                        the assistant keeps as memory, and anything you
                        publish at a link.
                    </li>
                    <li>
                        Records of activity: an audit log of chats, documents,
                        publications and organisation changes, including chat
                        titles, your email, the model used and its cost.
                    </li>
                    <li>
                        Server logs and backups, kept for periods {who} sets.
                    </li>
                </BulletList>
            </PublicSection>

            <PublicSection title="In your browser">
                <p>
                    Signing in sets one session cookie, needed to keep you
                    signed in. The app also keeps unsent message drafts, some
                    display preferences and, if you use in-browser voice,
                    downloaded speech models in your browser&apos;s storage.
                    There are no advertising or analytics cookies.
                </p>
            </PublicSection>

            <PublicSection title="Who else receives data">
                <p>
                    Which of these apply depends on how {who} has configured
                    this server:
                </p>
                <BulletList>
                    <li>
                        <strong className="font-medium text-gray-900">
                            AI model providers.
                        </strong>{" "}
                        When you use the assistant, your messages and the
                        documents and memory it needs are sent to the model
                        provider configured for this server, or to the one
                        whose key you added yourself. Each provider&apos;s own
                        terms govern what it keeps.
                    </li>
                    <li>
                        <strong className="font-medium text-gray-900">
                            Search and research services.
                        </strong>{" "}
                        Search queries the assistant writes, and the pages it
                        reads, go to the search provider configured here and to
                        those web sites.
                    </li>
                    <li>
                        <strong className="font-medium text-gray-900">
                            Speech.
                        </strong>{" "}
                        Server-side transcription and read-aloud send audio or
                        text to a speech provider. In-browser voice stays on
                        your device; it downloads its models from a public
                        model host the first time.
                    </li>
                    <li>
                        <strong className="font-medium text-gray-900">
                            Services you connect.
                        </strong>{" "}
                        If you connect another service, the assistant reads
                        from it and sends requests to it on your behalf.
                    </li>
                    <li>
                        <strong className="font-medium text-gray-900">
                            Error reports.
                        </strong>{" "}
                        The software can send crash reports to an
                        error-tracking service. Document text, messages, email
                        addresses and request details are removed before they
                        leave; they keep internal record numbers that only this
                        server can link to a person. They can be turned off,
                        or sent to the operator&apos;s own service instead; ask{" "}
                        {who} which applies here.
                    </li>
                    <li>
                        <strong className="font-medium text-gray-900">
                            Email.
                        </strong>{" "}
                        Sign-up, password-reset and invitation emails are sent
                        through the mail service {who} uses.
                    </li>
                </BulletList>
            </PublicSection>

            <PublicSection title="Chat between people">
                <p>
                    Where chat is turned on, messages between people are
                    end-to-end encrypted: the keys stay on your devices, and
                    the chat servers involved store only encrypted messages
                    they cannot read.
                </p>
                <p>
                    Chat servers can still see some things, because the
                    messages have to be delivered. The operator of this chat
                    server, and of any other server a conversation includes,
                    can see:
                </p>
                <BulletList>
                    <li>
                        who is in which conversation, who writes to whom, and
                        when;
                    </li>
                    <li>
                        each account&apos;s devices, display name and picture;
                    </li>
                    <li>conversation names and topics;</li>
                    <li>
                        chat addresses, server names and the network addresses
                        that connect to the server.
                    </li>
                </BulletList>
                <p>They cannot see the content of encrypted messages.</p>
            </PublicSection>

            <PublicSection title="How long data is kept, and deletion">
                <p>
                    Data is kept while your account exists. Deleting your
                    account removes your account, documents, memory and the
                    app&apos;s chat records from this server. Some copies are
                    not removed today: the assistant&apos;s stored
                    conversation history, saved copies of sources it cited,
                    files on workstation computers, and backups until they
                    expire. Messages you sent to other people stay on their
                    devices and on other servers. See{" "}
                    <Link href="/delete-account" className={publicLinkClassName}>
                        how to delete your account
                    </Link>{" "}
                    for the full detail.
                </p>
            </PublicSection>

            <PublicSection title="Your rights and questions">
                <p>
                    Depending on where you live, you may have the right to see,
                    correct, export or delete your data, and to object to how
                    it is used. These requests are answered by {who}. Write
                    to{" "}
                    <ContactAddress operator={operator} subject="Privacy request" />
                    .
                </p>
            </PublicSection>
        </PublicPage>
    );
}
