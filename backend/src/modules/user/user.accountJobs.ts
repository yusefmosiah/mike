// accountJobs — implementation behind the module facade.
import {
    deleteUserAccountData,
    listOrgsBlockingAccountDeletion,
} from "./user.dataCleanup";
import { NonRetryableJobError } from "../../lib/dbq/runner";
import { deleteFile } from "../../lib/storage";
import { DbJobDeferredError, type Db, type DbJob } from "../../lib/dbq/types";
import { authAdmin } from "../../lib/gotrue";
import { closeMatrixAccountsForUser, countOpenChatAccounts, describeCloseFailure } from "../matrix-identity/matrixIdentity.service";

/** How long a deletion waits before asking again while chat cannot be reached at all. */
const CHAT_UNCONFIGURED_RETRY_MS = 60 * 60 * 1000;
const CHAT_BUSY_RETRY_MS = 60 * 1000;

export async function handleAccountDelete(db: Db, job: DbJob): Promise<void> {
    const userId = job.payload.userId as string | undefined;
    if (!userId) return;
    const userEmail = (job.payload.userEmail as string | undefined) ?? null;

    // REFUSAL BEFORE DESTRUCTION. The route already answered 409 for an
    // account that is the sole admin of an organization with members or
    // content, but the org can change between the request and this job, and
    // this handler is also reachable by requeueing an old row. Ask first,
    // while nothing has been touched.
    //
    // Non-retryable on purpose: an organization does not acquire a second
    // admin because we asked twenty more times over the next few hours. The
    // row lands in `failed` with the reason legible on the first attempt.
    const blockers = await listOrgsBlockingAccountDeletion(db, userId);
    if (blockers.length > 0) {
        throw new NonRetryableJobError(
            `Account is the only admin of ${blockers.length} organization(s) that still hold members or content: ${blockers
                .map((b) => `${b.org_id} (${b.reason})`)
                .join(", ")}`,
        );
    }

    // CHAT ACCOUNT FIRST. The person's Matrix account on this install's
    // homeserver is closed before anything else is destroyed: every device
    // deleted, the account deactivated with erase, the row recorded as
    // closed. The database will not delete the auth user while the row is
    // anything else (20261211_02_matrix_account_lifecycle.sql), so this step
    // cannot be skipped, only delayed:
    // - the bridge switched off (or moved to another server name) while the
    //   person still has a chat account: nothing can close it, so the job
    //   DEFERS, hourly, without spending its retries and without ever
    //   reaching `failed` (and so the 30-day sweep of failed rows). Each
    //   deferral logs an error naming the job, and startup logs how many
    //   chat accounts are waiting (docs/matrix-identity.md);
    // - a provisioning attempt still holding its lease: defer a minute;
    // - a homeserver that fails: the job retries on the queue's backoff
    //   (maxAttempts 20, about eight hours) and then lands in `failed`,
    //   reported as an error; the failure hook (handleAccountDeleteFailed)
    //   adds an ALERT naming the job.
    // Nothing below has run in any of these cases. With the bridge off and
    // no chat account this does nothing.
    const chat = await closeMatrixAccountsForUser(db, userId);
    if (!chat.ok) {
        if (chat.kind !== "error" && chat.code === "chat_identity_unconfigured") {
            console.error("[account.delete] waiting: the chat account cannot be closed while chat is not configured", { job_id: job.id });
            throw new DbJobDeferredError(new Date(Date.now() + CHAT_UNCONFIGURED_RETRY_MS).toISOString(), "chat_identity_unconfigured");
        }
        if (chat.kind !== "error" && chat.code === "chat_identity_busy") {
            throw new DbJobDeferredError(new Date(Date.now() + CHAT_BUSY_RETRY_MS).toISOString(), "chat_identity_busy");
        }
        throw new Error(describeCloseFailure(chat));
    }

    // The whole cascade is deletes — idempotent by nature, so a crash midway
    // simply re-runs. The user's sessions were revoked by the route, so no new
    // data can appear underneath us.
    await deleteUserAccountData(db, userId, userEmail);

    // Erase the user's leftovers in the queue itself: export artifacts hold a
    // full copy of their data, and queued audit payloads hold titles/prompts.
    //
    // FILE BEFORE POINTER, and loudly. result.storage_path on these rows is
    // the only record of where the artifacts live, and the row purge below
    // destroys it. A swallowed storage failure here would let the purge
    // proceed and orphan a full copy of the user's data with nothing left
    // anywhere to retry the delete — so lookup and delete failures throw
    // instead: the job stays retryable (the route enqueues it with
    // maxAttempts 20) and the rows survive until their files are actually
    // gone. deleteUserAccountData already purged the exports/<userId>/
    // prefix with the same throwing semantics; this per-row pass covers
    // listings a storage backend serves stale.
    const { data: exportJobs, error: exportJobsError } = await db
        .from("db_jobs")
        .select("id, result")
        .eq("kind", "export.build")
        .filter("payload->>userId", "eq", userId);
    if (exportJobsError) {
        throw new Error(
            `Failed to load export jobs: ${exportJobsError.message}`,
        );
    }
    const exportRows = (exportJobs ?? []) as Pick<DbJob, "id" | "result">[];
    let artifactFailures = 0;
    for (const row of exportRows) {
        const path = row.result?.storage_path;
        if (typeof path === "string" && path.length > 0) {
            try {
                await deleteFile(path);
            } catch {
                artifactFailures += 1;
            }
        }
    }
    if (artifactFailures > 0) {
        throw new Error(
            `${artifactFailures}/${exportRows.length} export artifact deletes failed`,
        );
    }
    const { data: actorMemoryJobs, error: actorMemoryJobsError } = await db
        .from("db_jobs")
        .select("payload")
        .eq("kind", "memory.consolidate")
        .filter("payload->>actorUserId", "eq", userId);
    if (actorMemoryJobsError) {
        throw new Error("Failed to load account memory jobs");
    }
    const purges = [
        await db
            .from("db_jobs")
            .delete()
            .filter("payload->>userId", "eq", userId)
            .neq("id", job.id),
        await db
            .from("db_jobs")
            .delete()
            .filter("payload->base->>userId", "eq", userId)
            .neq("id", job.id),
        // Memory consolidation payloads intentionally use actorUserId: in a
        // shared project chat the actor is the owner of the app-memory pass.
        // storage.cleanup rows have no actorUserId and must survive erasure so
        // their already-durable object deletion can still complete.
        await db
            .from("db_jobs")
            .delete()
            .eq("kind", "memory.consolidate")
            .filter("payload->>actorUserId", "eq", userId)
            .neq("id", job.id),
    ];
    for (const purge of purges) {
        if (purge.error) {
            throw new Error(
                `Failed to purge queue rows: ${purge.error.message}`,
            );
        }
    }

    // Deleting this actor's queued app pass also removes any project pass it
    // carried. Recompute surviving organization-project status after those
    // rows are gone so their UI cannot remain permanently "scheduled".
    const projectEpochs = new Map<string, number>();
    for (const row of (actorMemoryJobs ?? []) as Array<{
        payload?: Record<string, unknown>;
    }>) {
        const projectId = row.payload?.projectId;
        const epoch = Number(row.payload?.projectEpoch);
        if (
            typeof projectId === "string" &&
            projectId &&
            Number.isSafeInteger(epoch) &&
            epoch >= 0
        ) {
            projectEpochs.set(projectId, epoch);
        }
    }
    for (const [projectId, epoch] of projectEpochs) {
        const { data: file, error: fileError } = await db
            .from("memory_files")
            .select("id")
            .eq("scope", "project")
            .eq("project_id", projectId)
            .eq("epoch", epoch)
            .maybeSingle();
        if (fileError) throw new Error("Failed to refresh project memory status");
        if (!file?.id) continue;
        const { error: refreshError } = await db.rpc(
            "refresh_memory_file_status",
            {
                p_memory_file_id: file.id,
                p_expected_epoch: epoch,
                p_current_job_id: job.id,
                p_requested_status: "idle",
                p_error_code: null,
            },
        );
        if (refreshError) {
            throw new Error("Failed to refresh project memory status");
        }
    }

    // The auth user goes LAST, and only once every row above is gone.
    //
    // The data cascade removes personal content and detaches retained
    // organization content first. Version triggers preserve cleanup intent;
    // only after that work succeeds do we remove the authentication identity.
    const { error } = await authAdmin().admin.deleteUser(userId);
    // "not found" is success: a previous attempt got this far before dying.
    if (error && !/not\s*found/i.test(error.message))
        throw new Error(`Failed to delete auth user: ${error.message}`);
}

/**
 * Failure hook for account.delete (jobs/registry.ts): the job ran out of
 * attempts. When the person's chat account is still open, that is why, and
 * nothing of theirs was deleted: say so loudly, naming the job. The queue
 * deletes failed rows 30 days after they failed (lib/dbq/runner.ts), after
 * which no record of the unfinished deletion is left.
 */
export async function handleAccountDeleteFailed(db: Db, job: DbJob): Promise<void> {
    const userId = job.payload.userId as string | undefined;
    if (!userId) return;
    const open = await countOpenChatAccounts(db, userId);
    if (open === 0) return;
    // null: the table could not be read; say so rather than stay quiet.
    console.error(
        "[account.delete] ALERT account deletion failed with the chat account still open; nothing was deleted. Fix the homeserver and set the job back to pending within 30 days, before the queue sweeps it (docs/matrix-identity.md)",
        { job_id: job.id, open_chat_accounts: open ?? "unknown" },
    );
}
