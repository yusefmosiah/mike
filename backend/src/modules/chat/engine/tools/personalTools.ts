import { GOOGLE_DRIVE_TOOL_PREFIX } from "../../../../lib/integrations/googleDrive";
import { isGoogleWorkspaceTool } from "../../../../lib/integrations/googleWorkspace";
import { COMPUTER_TOOLS } from "./toolSchemas";

const COMPUTER_TOOL_NAMES = new Set(COMPUTER_TOOLS.map((tool) => tool.function.name));

/**
 * Tools that act as the sender's own accounts: their MCP connectors, Google
 * Drive, Gmail and Calendar, and the computer their helper app connects.
 * The names match how the dispatcher routes a call (toolDispatcher.ts), so a
 * call the dispatcher would send to one of these is one this says yes to.
 *
 * A turn other people can see, or one a guest sends into someone else's
 * thread, neither offers nor runs any of them (streaming.ts): the transcript
 * would show the sender's private data to everyone in the thread.
 */
export function isPersonalTool(name: string): boolean {
  return (
    name.startsWith("mcp_") ||
    name.startsWith(GOOGLE_DRIVE_TOOL_PREFIX) ||
    isGoogleWorkspaceTool(name) ||
    COMPUTER_TOOL_NAMES.has(name)
  );
}
