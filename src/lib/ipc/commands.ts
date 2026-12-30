// Typed wrappers over Tauri commands. Types come from ts-rs bindings generated from Rust
// (`npm run gen:types`), so the IPC contract has exactly one source of truth.
import { invoke, Channel } from "@tauri-apps/api/core";
import type { ActiveSelection } from "$lib/generated/bindings/ActiveSelection";
import type { AppInfo } from "$lib/generated/bindings/AppInfo";
import type { AttachmentMeta } from "$lib/generated/bindings/AttachmentMeta";
import type { Capabilities } from "$lib/generated/bindings/Capabilities";
import type { ChatDetail } from "$lib/generated/bindings/ChatDetail";
import type { ChatSummary } from "$lib/generated/bindings/ChatSummary";
import type { ChatId } from "$lib/generated/bindings/ChatId";
import type { Error as CoreError } from "$lib/generated/bindings/Error";
import type { ImageSupport } from "$lib/generated/bindings/ImageSupport";
import type { KindSpec } from "$lib/generated/bindings/KindSpec";
import type { ProviderKind } from "$lib/generated/bindings/ProviderKind";
import type { ProviderPreset } from "$lib/generated/bindings/ProviderPreset";
import type { ProviderConfig } from "$lib/generated/bindings/ProviderConfig";
import type { ProviderInput } from "$lib/generated/bindings/ProviderInput";
import type { ProviderTestResult } from "$lib/generated/bindings/ProviderTestResult";
import type { RunEvent } from "$lib/generated/bindings/RunEvent";
import type { RunId } from "$lib/generated/bindings/RunId";
import type { RunStarted } from "$lib/generated/bindings/RunStarted";
import type { SentForm } from "$lib/generated/bindings/SentForm";
import type { StoredMessage } from "$lib/generated/bindings/StoredMessage";
import type { SecretProbe } from "$lib/generated/bindings/SecretProbe";
import type { Settings } from "$lib/generated/bindings/Settings";
import type { TlsMode } from "$lib/generated/bindings/TlsMode";
import type { ApprovalDecision } from "$lib/generated/bindings/ApprovalDecision";
import type { KeyValueInput } from "$lib/generated/bindings/KeyValueInput";
import type { McpAuth } from "$lib/generated/bindings/McpAuth";
import type { McpAuthInput } from "$lib/generated/bindings/McpAuthInput";
import type { McpServerInput } from "$lib/generated/bindings/McpServerInput";
import type { McpServerStatus } from "$lib/generated/bindings/McpServerStatus";
import type { McpServerView } from "$lib/generated/bindings/McpServerView";
import type { McpTransport } from "$lib/generated/bindings/McpTransport";
import type { PermissionScope } from "$lib/generated/bindings/PermissionScope";
import type { ScopedServerView } from "$lib/generated/bindings/ScopedServerView";
import type { ScopedToolView } from "$lib/generated/bindings/ScopedToolView";
import type { ToolAccess } from "$lib/generated/bindings/ToolAccess";
import type { ToolCallInfo } from "$lib/generated/bindings/ToolCallInfo";
import type { ToolCallStatus } from "$lib/generated/bindings/ToolCallStatus";
import type { ToolInfo } from "$lib/generated/bindings/ToolInfo";
import type { ToolLoading } from "$lib/generated/bindings/ToolLoading";
import type { ToolPolicy } from "$lib/generated/bindings/ToolPolicy";
import type { ToolSettings } from "$lib/generated/bindings/ToolSettings";
import type { Agent } from "$lib/generated/bindings/Agent";
import type { AgentInput } from "$lib/generated/bindings/AgentInput";
import type { AgentSchedule } from "$lib/generated/bindings/AgentSchedule";
import type { AgentServerAccess } from "$lib/generated/bindings/AgentServerAccess";
import type { MissedRunPolicy } from "$lib/generated/bindings/MissedRunPolicy";
import type { PickedAttachments } from "$lib/generated/bindings/PickedAttachments";
import type { ImportProgress } from "$lib/generated/bindings/ImportProgress";
import type { ModelRef } from "$lib/generated/bindings/ModelRef";
import type { Recurrence } from "$lib/generated/bindings/Recurrence";
import type { ScheduleInput } from "$lib/generated/bindings/ScheduleInput";
import type { ScheduleOutcome } from "$lib/generated/bindings/ScheduleOutcome";
import type { NativeFileLocation } from "$lib/generated/bindings/NativeFileLocation";
import type { NativeFolder } from "$lib/generated/bindings/NativeFolder";
import type { NativeToolsStatus } from "$lib/generated/bindings/NativeToolsStatus";
import type { NativeToolsSettings } from "$lib/generated/bindings/NativeToolsSettings";
import type { CommandNetwork } from "$lib/generated/bindings/CommandNetwork";
import type { GitIdentity } from "$lib/generated/bindings/GitIdentity";
import type { FoundGitIdentity } from "$lib/generated/bindings/FoundGitIdentity";
import type { SandboxStatus } from "$lib/generated/bindings/SandboxStatus";
import type { Artifact } from "$lib/generated/bindings/Artifact";
import type { ArtifactToolsStatus } from "$lib/generated/bindings/ArtifactToolsStatus";
import type { CanvasFrame } from "$lib/generated/bindings/CanvasFrame";
import type { IsolationStatus } from "$lib/generated/bindings/IsolationStatus";
import type { CanvasSpec } from "$lib/generated/bindings/CanvasSpec";
import type { ChartSpec } from "$lib/generated/bindings/ChartSpec";
import type { ChartSeries } from "$lib/generated/bindings/ChartSeries";
import type { ChartPoint } from "$lib/generated/bindings/ChartPoint";
import type { ChartType } from "$lib/generated/bindings/ChartType";
import type { ChartX } from "$lib/generated/bindings/ChartX";

export type {
  CommandNetwork,
  FoundGitIdentity,
  GitIdentity,
  NativeFileLocation,
  NativeFolder,
  NativeToolsSettings,
  NativeToolsStatus,
  SandboxStatus,
  Artifact,
  ArtifactToolsStatus,
  CanvasFrame,
  IsolationStatus,
  CanvasSpec,
  ChartSpec,
  ChartSeries,
  ChartPoint,
  ChartType,
  ChartX,
  Agent,
  AgentInput,
  AgentSchedule,
  AgentServerAccess,
  MissedRunPolicy,
  PickedAttachments,
  ImportProgress,
  ModelRef,
  Recurrence,
  ScheduleInput,
  ScheduleOutcome,
  ActiveSelection,
  AppInfo,
  ApprovalDecision,
  AttachmentMeta,
  Capabilities,
  ChatDetail,
  ChatId,
  ChatSummary,
  CoreError,
  ImageSupport,
  KeyValueInput,
  KindSpec,
  ProviderKind,
  ProviderPreset,
  McpAuth,
  McpAuthInput,
  McpServerInput,
  McpServerStatus,
  McpServerView,
  McpTransport,
  PermissionScope,
  ScopedServerView,
  SentForm,
  ScopedToolView,
  ProviderConfig,
  ProviderInput,
  ProviderTestResult,
  RunEvent,
  RunId,
  RunStarted,
  SecretProbe,
  Settings,
  StoredMessage,
  TlsMode,
  ToolAccess,
  ToolCallInfo,
  ToolCallStatus,
  ToolInfo,
  ToolLoading,
  ToolPolicy,
  ToolSettings,
};

/** Partial settings update: any sections, any of their fields. Rust validates it. */
export type SettingsPatch = { [S in keyof Settings]?: Partial<Settings[S]> };

export function isCoreError(value: unknown): value is CoreError {
  return typeof value === "object" && value !== null && "kind" in value;
}

export function describeError(error: unknown): string {
  if (isCoreError(error)) {
    return "message" in error ? error.message : error.kind.replace(/_/g, " ");
  }
  return error instanceof Error ? error.message : String(error);
}

export const commands = {
  getAppInfo: () => invoke<AppInfo>("get_app_info"),

  getSettings: () => invoke<Settings>("get_settings"),
  /** Returns the settings as stored; rejects (changing nothing) if the patch is invalid. */
  updateSettings: (patch: SettingsPatch) => invoke<Settings>("update_settings", { patch }),

  /** `providerId`/`model` are ignored (pass null) for agent chats: Rust uses the agent's.
   * `sendInFull`: those of `attachmentIds` never to send as a preview. */
  startRun(
    chatId: ChatId,
    providerId: string | null,
    model: string | null,
    prompt: string,
    attachmentIds: string[],
    sendInFull: string[],
    replaceFrom: string | null,
    onEvent: (event: RunEvent) => void,
  ): Promise<RunStarted> {
    const channel = new Channel<RunEvent>();
    channel.onmessage = onEvent;
    return invoke<RunStarted>("start_run", { chatId, providerId, model, prompt, attachmentIds, sendInFull, replaceFrom, onEvent: channel });
  },

  listChats: () => invoke<ChatSummary[]>("list_chats"),
  searchChats: (query: string) => invoke<ChatSummary[]>("search_chats", { query }),
  createChat: (agentId: string | null = null) => invoke<ChatSummary>("create_chat", { agentId }),
  getChat: (id: ChatId) => invoke<ChatDetail>("get_chat", { id }),
  renameChat: (id: ChatId, title: string) => invoke<void>("rename_chat", { id, title }),
  deleteChat: (id: ChatId) => invoke<void>("delete_chat", { id }),
  pickAttachments: (includeImages: boolean) =>
    invoke<PickedAttachments>("pick_attachments", { includeImages }),
  attachmentDataUrl: (attachmentId: string) =>
    invoke<string>("attachment_data_url", { attachmentId }),

  cancelRun: (runId: RunId) => invoke<boolean>("cancel_run", { runId }),

  probeSecretStore: () => invoke<SecretProbe>("probe_secret_store"),

  listProviders: () => invoke<ProviderConfig[]>("list_providers"),
  listProviderKinds: () => invoke<KindSpec[]>("list_provider_kinds"),
  saveProvider: (input: ProviderInput) => invoke<ProviderConfig>("save_provider", { input }),
  deleteProvider: (id: string) => invoke<void>("delete_provider", { id }),
  testProvider: (id: string) => invoke<ProviderTestResult>("test_provider", { id }),
  getModelCapabilities: (providerId: string, model: string) =>
    invoke<Capabilities>("get_model_capabilities", { providerId, model }),
  getActiveSelection: () => invoke<ActiveSelection | null>("get_active_selection"),
  setActiveSelection: (selection: ActiveSelection) => invoke<void>("set_active_selection", { selection }),

  // MCP connections & tool security (Phase 3).
  listMcpServers: () => invoke<McpServerView[]>("list_mcp_servers"),
  /** Returns the server id. Changes to how the server is reached reconnect it in the
   * background, unless `connect` says the caller does so next with `reconnectMcpServer`.
   * Disabled servers never connect. */
  saveMcpServer: (input: McpServerInput, connect: boolean) =>
    invoke<string>("save_mcp_server", { input, connect }),
  deleteMcpServer: (id: string) => invoke<void>("delete_mcp_server", { id }),
  setMcpServerEnabled: (id: string, enabled: boolean) =>
    invoke<void>("set_mcp_server_enabled", { id, enabled }),
  /** Resolves once the server connected, failed or was cancelled (a first start can take minutes). */
  reconnectMcpServer: (id: string) => invoke<void>("reconnect_mcp_server", { id }),
  cancelMcpConnect: (id: string) => invoke<void>("cancel_mcp_connect", { id }),
  /** Starts a browser sign-in in the background; progress arrives as status changes. */
  mcpSignIn: (id: string) => invoke<void>("mcp_sign_in", { id }),
  mcpCancelSignIn: (id: string) => invoke<void>("mcp_cancel_sign_in", { id }),
  mcpSignOut: (id: string) => invoke<void>("mcp_sign_out", { id }),
  setMcpToolPolicy: (serverId: string, tool: string, policy: ToolPolicy) =>
    invoke<void>("set_mcp_tool_policy", { serverId, tool, policy }),
  setMcpDefaultPolicy: (serverId: string, policy: ToolPolicy) =>
    invoke<void>("set_mcp_default_policy", { serverId, policy }),
  resetMcpToolPolicies: (serverId: string) => invoke<void>("reset_mcp_tool_policies", { serverId }),
  /** `accept` is the instructions text the user reviewed; `null` turns them off. */
  setMcpInstructions: (serverId: string, accept: string | null) =>
    invoke<void>("set_mcp_instructions", { serverId, accept }),
  // Scoped permissions: per-chat overrides and agent-owned access.
  listToolPermissions: (scope: PermissionScope) =>
    invoke<ScopedServerView[]>("list_tool_permissions", { scope }),
  setChatServerEnabled: (chatId: string, serverId: string, enabled: boolean) =>
    invoke<void>("set_chat_server_enabled", { chatId, serverId, enabled }),
  /** `null` returns the tool to the connection's policy. */
  setChatToolPolicy: (chatId: string, serverId: string, tool: string, policy: ToolPolicy | null) =>
    invoke<void>("set_chat_tool_policy", { chatId, serverId, tool, policy }),
  resetChatToolPermissions: (chatId: string, serverId: string | null) =>
    invoke<void>("reset_chat_tool_permissions", { chatId, serverId }),
  /** `null` removes the server from the agent. */
  setAgentServerAccess: (agentId: string, serverId: string, access: AgentServerAccess | null) =>
    invoke<Agent>("set_agent_server_access", { agentId, serverId, access }),
  getToolSettings: () => invoke<ToolSettings>("get_tool_settings"),
  setToolSettings: (settings: ToolSettings) => invoke<void>("set_tool_settings", { settings }),
  resolveToolApproval: (runId: RunId, callId: string, decision: ApprovalDecision) =>
    invoke<boolean>("resolve_tool_approval", { runId, callId, decision }),
  /** Answers a question a running call asked (`network_ask`); false if it's no longer open. */
  resolveToolAsk: (runId: RunId, askId: string, decision: ApprovalDecision) =>
    invoke<boolean>("resolve_tool_ask", { runId, askId, decision }),

  // Built-in native tools. Folders are picked natively and named by alias, never by path.
  /** Never starts the sandbox's network check: `sandbox.network_pending` until something has. */
  getNativeToolsStatus: () => invoke<NativeToolsStatus>("get_native_tools_status"),
  /** The status once the sandbox's network check is done; the first call runs it (seconds). */
  checkCommandNetwork: () => invoke<NativeToolsStatus>("check_command_network"),
  /** Turning it on shows a native confirmation dialog (Rust); declining returns the settings unchanged. */
  setUnsandboxedCommands: (allow: boolean) => invoke<Settings>("set_unsandboxed_commands", { allow }),
  setNameLookups: (allow: boolean) => invoke<Settings>("set_name_lookups", { allow }),
  /** The name and email in the user's own git settings, read by the host; nothing is saved. */
  readGitIdentity: () => invoke<FoundGitIdentity>("read_git_identity"),
  listNativeFolders: (scope: PermissionScope) => invoke<NativeFolder[]>("list_native_folders", { scope }),
  /** Opens the folder picker; resolves to the scope's folders (unchanged if cancelled). */
  addNativeFolder: (scope: PermissionScope) => invoke<NativeFolder[]>("add_native_folder", { scope }),
  setNativeFolderWritable: (scope: PermissionScope, name: string, writable: boolean) =>
    invoke<NativeFolder[]>("set_native_folder_writable", { scope, name, writable }),
  removeNativeFolder: (scope: PermissionScope, name: string) =>
    invoke<NativeFolder[]>("remove_native_folder", { scope, name }),
  openWorkspaceFolder: (chatId: ChatId) => invoke<void>("open_workspace_folder", { chatId }),
  /** A scope's allowed network domains, as Rust stores them (canonical). */
  listNativeDomains: (scope: PermissionScope) => invoke<string[]>("list_native_domains", { scope }),
  /** Rust checks and normalizes the entry; rejects with the reason when it can't be allowed. */
  addNativeDomain: (scope: PermissionScope, domain: string) =>
    invoke<string[]>("add_native_domain", { scope, domain }),
  removeNativeDomain: (scope: PermissionScope, domain: string) =>
    invoke<string[]>("remove_native_domain", { scope, domain }),
  /** Where a native tool call's relative `path` is now (resolved in Rust); `null` if gone. */
  nativeFileLocation: (chatId: ChatId, path: string) =>
    invoke<NativeFileLocation | null>("native_file_location", { chatId, path }),
  /** Reveals that file in the OS file manager; Rust re-resolves the path. */
  revealNativeFile: (chatId: ChatId, path: string) => invoke<void>("reveal_native_file", { chatId, path }),

  // Artifacts (charts, canvases) created by built-in tools, rendered from storage.
  getArtifactToolsStatus: () => invoke<ArtifactToolsStatus>("get_artifact_tools_status"),
  getArtifact: (chatId: ChatId, id: string) => invoke<Artifact>("get_artifact", { chatId, id }),
  /** Whether canvases can run here. Waits (up to 10 s) for the startup check, so callers
   *  load it in the background and show a pending state meanwhile. */
  getIsolationStatus: () => invoke<IsolationStatus>("get_isolation_status"),
  /** Starts a canvas: a sandboxed frame URL whose token loads only this chat's canvas.
   *  Refused unless webview isolation is enforced on this computer. */
  mintCanvasToken: (chatId: ChatId, artifactId: string) =>
    invoke<CanvasFrame>("mint_canvas_token", { chatId, artifactId }),
  /** Ends a frame's access (Stop, or its card unmounting); the token never works again. */
  revokeCanvasToken: (token: string) => invoke<void>("revoke_canvas_token", { token }),
  /** Saves a canvas as an `.html` file through the native save dialog (Rust reads the page
   *  and picks nothing from here). Resolves to false when the dialog was cancelled. */
  exportCanvas: (chatId: ChatId, artifactId: string) => invoke<boolean>("export_canvas", { chatId, artifactId }),

  // User-configured agents and schedules.
  listAgents: () => invoke<Agent[]>("list_agents"),
  saveAgent: (input: AgentInput) => invoke<Agent>("save_agent", { input }),
  deleteAgent: (id: string) => invoke<void>("delete_agent", { id }),
  listSchedules: (agentId: string | null = null) => invoke<AgentSchedule[]>("list_schedules", { agentId }),
  saveSchedule: (input: ScheduleInput) => invoke<AgentSchedule>("save_schedule", { input }),
  setScheduleEnabled: (id: string, enabled: boolean) =>
    invoke<AgentSchedule>("set_schedule_enabled", { id, enabled }),
  deleteSchedule: (id: string) => invoke<void>("delete_schedule", { id }),
  runScheduleNow: (id: string) => invoke<ChatSummary>("run_schedule_now", { id }),
};
