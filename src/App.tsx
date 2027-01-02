import type { ElementType } from "react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AppWindow,
  ArrowBendUpLeft,
  CaretDown,
  CaretRight,
  Check,
  Columns,
  Copy,
  DotsSixVertical,
  DotsThree,
  Eye,
  EyeSlash,
  FolderSimple,
  Funnel,
  GearSix,
  GitDiff,
  GithubLogo,
  HardDrives,
  Laptop,
  MagnifyingGlass,
  Monitor,
  Plug,
  Plus,
  Rows,
  Sparkle,
  SquaresFour,
  Tag,
  Terminal as TerminalGlyph,
  TextT,
  Trash,
  Tray,
  X,
} from "@phosphor-icons/react";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import { homeDir } from "@tauri-apps/api/path";
import { getCurrentWindow } from "@tauri-apps/api/window";

import { Button } from "@/components/ui/button";
import { Loader } from "@/components/ui/loader";
import { FocusHUD } from "@/components/ui/focus-hud";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { getThemeMode, onThemeModeChange, setThemeMode, type ThemeMode } from "./theme";
import { NotificationsInbox } from "./components/NotificationsInbox";
import { NotificationToaster } from "./components/NotificationToaster";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { WindowControls, WindowResizeEdges } from "./components/WindowChrome";
import { UpdateToast } from "./components/UpdateToast";
import { IS_MAC, IS_WINDOWS } from "./lib/platform";
import { EDITOR_PREF_KEY } from "./lib/fileLinks";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { dropPointToCss, dropText, paneAtPoint } from "./lib/fileDrop";
import { uiScaleFactor } from "./uiScale";
import { AgentsBoard } from "./components/AgentsBoard";
import { AgentsQueue } from "./components/AgentsQueue";
import { AgentsSidebar, RobotIcon } from "./components/AgentsSidebar";
import { SidebarScroll } from "./components/SidebarScroll";
import { Input } from "./components/ui/input";
import { FilterChip } from "./components/ui/filter-chip";
import { CommandPalette } from "./components/CommandPalette";
import { ConfirmHost } from "./components/ConfirmHost";
import { HandoffSheet } from "./components/HandoffSheet";
import { handoffReady, handoffSource, requestHandoff } from "./lib/handoff";
import { ToastHost } from "./components/ToastHost";
import { requestConfirm } from "./lib/confirm";
import { errorCode, translateError } from "./lib/errors";
import { agentBinaryName } from "./lib/shellAgentNotice";
import { resumeCandidates, showAgentResumeInvite } from "./lib/agentResume";
import {
  isRunningAgent,
  paneRunningAgent,
  tabRunningAgent,
  windowCloseConfirms,
  workspaceRunningAgent,
} from "./lib/closeGuard";
import { dismissToast, pushToast, toastError } from "./lib/toast";
import { listenThenRead, newerInstall, updateToastView } from "./lib/updateToast";
import {
  hostingIntroToastInput,
  shouldShowHostingIntroToast,
} from "./lib/hostingIntroToast";
import {
  sandboxWarningTitleKey,
  sandboxWarningToastInput,
} from "./lib/sandboxWarning";
import {
  authAlertMessageKey,
  authAlertToastInput,
  withRuntimeAuthAlert,
  withoutAuthAlert,
  withoutRecoveredAuthAlerts,
} from "./lib/authAlert";
import { agentOpenUrlToastInput } from "./lib/agentOpenUrlToast";
import { worktreeSetupToastInput } from "./lib/worktreeSetupToast";
import { agentAlertToast } from "./lib/agentUsage";
import {
  LaunchConfigScreen,
  type LaunchConfigDraftState,
} from "./components/LaunchConfigScreen";
import { OrbitScreen, type FocusSessionRequest } from "./components/orbit/OrbitScreen";
import { ORBIT_COMPOSE_EVENT } from "./lib/orbitCompose";
import { guardDesignExit, ORBIT_DESIGN_EVENT } from "./lib/orbitDesign";
import { onFocusSession } from "./lib/orbit";
import { formatElapsed } from "./lib/agentTree";
import { useNow } from "./components/ui/loading";
import { ShortcutsPanel } from "./components/ShortcutsPanel";
import { EmptySessions } from "./components/EmptySessions";
import { OrbitIcon } from "./components/icons/OrbitIcon";
import { ShellGlyph } from "./components/icons/ShellGlyph";
import { agentGlyph } from "./components/icons/agentGlyph";
import { ConnectionsView } from "./components/ConnectionsView";
import {
  HostFormDialog,
  type HostDialogState,
} from "./components/HostFormDialog";
import { knownHostsRemoveCommand } from "./lib/canoFailure";
import { HostPicker } from "./components/HostPicker";
import {
  BroadcastBar,
  BroadcastConfirmDialog,
  type BroadcastTarget,
} from "./components/BroadcastBar";
import { ptyExitEndsSession } from "./lib/sessionExit";
import {
  SESSION_DOT_CLASS,
  SESSION_DOT_LABEL_KEY,
  sessionDot,
} from "./lib/sessionCard";
import {
  hostFormFromDetected,
  hostInputFromDetected,
  liveSshNote,
  runningCommands,
  targetLabel,
} from "./lib/typedSsh";
import {
  broadcastLineOnToggle,
  classifyBroadcastInput,
} from "./lib/broadcastInput";
import type { SshNoteAction } from "./components/SshTypedNote";
import {
  daemonRow,
  hereSessionIds as remoteHereSessionIds,
  type DaemonNoteAction,
  type PaneDaemonNote,
} from "./lib/remoteDaemon";
import { RemotePasswordNote } from "./components/RemotePasswordNote";
import { RemoteCloseDialog, type RemoteCloseAnswer } from "./components/RemoteCloseDialog";
import {
  WindowCloseDialog,
  type WindowCloseAnswer,
  type WindowCloseRow,
} from "./components/WindowCloseDialog";
import {
  headerWindowName,
  isSeparate,
  moveTargets,
  otherWindowName,
  sessionCountForPrompt,
  windowName,
  windowWorkspaces,
} from "./lib/windowsView";
import {
  hostDaemonId,
  remoteAgentWaitOnDrop,
  remoteGuardBar,
  type RemoteGuardBar,
} from "./lib/remoteTab";
import {
  clockTime,
  isTailnetHost,
  liveTailnetSessions,
  presentDevices,
  presentIn,
  tailnetDeviceLabel,
  tailnetHostOf,
} from "./lib/tailnet";
import { useTailnetDeviceList } from "./lib/useTailnetDeviceList";
import { useTailnetHere } from "./lib/useTailnetHere";
import { TailnetHerePill } from "./components/TailnetHerePill";
import { RemoteDaemonNote } from "./components/RemoteDaemonNote";
import { SshSwapToast } from "./components/SshSwap";
import { DockerIcon } from "./components/icons/DockerIcon";
import { NewSessionPrompt } from "./components/NewSessionPrompt";
import { WorktreeCreateDialog } from "./components/WorktreeCreateDialog";
import { WorktreesView } from "./components/WorktreesView";
import { StatsView } from "./components/StatsView";
import { DiffView } from "./components/DiffView";
import { FilesScreen, closeScreenFile } from "./components/FilesScreen";
import { GitHistoryView } from "./components/GitHistoryView";
import { DockerScreen } from "./components/DockerScreen";
import { ServicesScreen } from "./components/ServicesScreen";
import { HistoryPanel } from "./components/HistoryPanel";
import { HeaderPanelIcon, SidePanelBar, type PanelTab } from "./components/SidePanelBar";
import {
  escClosesPanel,
  litPanel,
  panelAriaLabel,
  panelClick,
  panelIndicator,
  parseSideView,
  visiblePanels,
  type PanelKind,
} from "./lib/sidePanel";
import { ContainerLogsView } from "./components/ContainerLogsView";
import { ContainerShellBanner, ContainerStrip } from "./components/ContainerStrip";
import { ContainerFilesPanel } from "./components/ContainerFilesPanel";
import {
  baseName,
  containerFilesTarget,
  dirtyEditorsOf,
  isEditorDirty,
  openDiffTab as openDiffContentTab,
  openEditorTab,
  openHistoryTab,
  parseContentView,
  setEditorDirty,
} from "./lib/contentTabs";
import { PrListView } from "./components/PrListView";
import { GitScreen } from "./components/GitScreen";
import { activeFile, allScreenEditors, closeTarget, screenOf, sideSlotView, sshTunnelTargets } from "./lib/screens";
import { openGitScreen } from "./lib/gitScreen";
import { PrDetailView } from "./components/PrDetailView";
import { SubagentDetail } from "./components/SubagentViewer";
import {
  AGENTS_BELOW_DEFAULT_HEIGHT,
  AGENTS_BELOW_HEIGHT_KEY,
  AGENTS_SIDE_DEFAULT_WIDTH,
  AGENTS_SIDE_WIDTH_KEY,
  agentsBelowHeight,
  agentsSideWidth,
  parseAgentsBelowHeight,
  parseAgentsSideWidth,
} from "./lib/subagentList";
import { ForgePanel } from "./components/ForgePanel";
import { PasteConfirmDialog } from "./components/PasteConfirmDialog";
import { PermissionsInvite } from "./components/PermissionsInvite";
import { SnippetArgsDialog } from "./components/SnippetArgsDialog";
import { SaveSnippetDialog } from "./components/SaveSnippetDialog";
import { SnippetSecretDialog } from "./components/SnippetSecretDialog";
import type { SnippetInviteAction } from "./components/BlockList";
import { DiffStat } from "./components/DiffStat";
import { SessionHoverCard } from "./components/SessionHoverCard";
import { SortableSessions } from "./components/SortableSessions";
import { PromptDialog } from "./components/PromptDialog";
import { TerminalSearch } from "./components/TerminalSearch";
import {
  SettingsView,
  type DetailsPref,
  type StartupMode,
} from "./components/SettingsView";
import { TabBar, tabLabel } from "./components/TabBar";
import {
  requestTerminalRelayout,
  FONT_SIZE_EVENT,
  getDefaultFontSize,
  setDefaultFontSize,
  setDefaultLineHeight,
  getDefaultLineHeight,
  LINE_HEIGHT_EVENT,
  TERMINAL_CELL_WIDTH,
  TerminalView,
  type PaneMenu,
} from "./components/TerminalView";
import { parseLineHeightPref } from "./lib/lineHeight";
import { PromptQueue } from "./components/PromptQueue";
import { usePromptQueue } from "./components/usePromptQueue";
import {
  activateTab,
  activateWorkspace,
  closePane,
  closeSideView,
  closeTab,
  closeWorkspace,
  createSession,
  createTab,
  createWorkspace,
  moveTab,
  moveWorkspace,
  userConfigPath,
  disposeSession,
  dockerAvailable,
  dockerListContainers,
  ackDriftWarning,
  bootGate,
  bootSnapshot,
  configWarnings,
  onConfigPrefs,
  onConfigWarnings,
  onLayoutNotice,
  onParked,
  onUnparked,
  undoClose,
  onAgentOpenUrl,
  onWorktreeSetup,
  onAgentSandboxWarning,
  onAgentAuthAlert,
  onAgentAlert,
  type AuthAlertKind,
  onAppReady,
  onBootFailed,
  focusPane,
  focusBack,
  focusDirection,
  movePane,
  movePaneToTab,
  swapPaneWithNeighbor,
  swapPanes,
  togglePaneZoom,
  layoutState,
  leafSessions,
  listApprovals,
  listSessions,
  newWindow,
  windowsState,
  onWindowsChanged,
  onWindowCloseAsked,
  renameWindow,
  moveWorkspaceToWindow,
  closeWindow,
  closeWindowPlan,
  type WindowsView,
  type WindowClosePlan,
  applyLaunchConfig,
  deleteLaunchConfig,
  launchConfigSeed,
  listLaunchConfigs,
  type LaunchConfig,
  type LaunchConfigId,
  onAnyAgentReady,
  onApprovalRequested,
  onApprovalResolved,
  onLaunchConfigPrefill,
  onLayoutChanged,
  onSessionCommand,
  onSessionCwd,
  onTypedSshDetected,
  onRemoteDaemonChanged,
  onRemoteDaemonOffer,
  remoteDaemonConsent,
  remoteDaemonInstall,
  remoteDaemonQuiet,
  sshTypedDeny,
  type TypedSshDetected,
  type ReplacedShell,
  onSessionIntegration,
  onSessionRemoteChips,
  onSessionStatus,
  onSessionTransport,
  remoteAgentWithoutJail,
  remoteSessionCreate,
  remoteSessionOpen,
  tailnetDropDevice,
  remoteSessionDetach,
  remoteElsewhereSessions,
  getPref,
  sessionIntegration as fetchSessionIntegration,
  sessionRemoteChips,
  type Integration,
  type RemoteChips,
  type SessionTransport,
  filesSearch,
  type FileSearchResult,
  backTab,
  openFilesPanel,
  openServicesPanel,
  openAgentsPanel,
  openGitPanel,
  openDockerPanel,
  openHistoryPanel,
  openViewTab,
  toggleAgentQueue,
  paneSession,
  listSubagents,
  focusSubagent,
  onSubagentsChanged,
  agentsDrawerList,
  agentsDrawerCollapse,
  agentsDrawerOpen,
  onAgentsDrawerChanged,
  agentPause,
  agentStopTurn,
  type DrawerState,
  detectedAgent,
  canResumeAgentSession,
  resumeAgentSession,
  resumeShellConversation,
  dismissShellResumeOffer,
  type AgentRunner,
  onAgentDetected,
  type AgentDetectedPayload,
  type DetectedAgent,
  type SubagentSnapshot,
  renameWorkspace,
  onRepoChanged,
  onRepoReconciled,
  repoSnapshots as fetchRepoSnapshots,
  sessionBracketedPaste,
  sessionCwd,
  sessionMarkSeen,
  sessionGitStatus,
  setAgentMatchPattern,
  submitRichInput,
  submitShellLine,
  setPref,
  setSideViewExpanded,
  setSideViewRatio,
  setSplitRatio,
  setWorkspaceColor,
  setWorkspaceGroup,
  splitPane,
  type ApprovalRequest,
  type LayoutState,
  type Loaded,
  type RepoSnapshot,
  type ServicesSection,
  type PaneId,
  type Session,
  type Tab,
  type SessionCommand,
  type ConflictState,
  type SessionCwd,
  type SessionGitStatus,
  type SessionId,
  type TabId,
  type SessionKind,
  type SplitKind,
  type Workspace,
  type Host,
  type HostGroup,
  broadcastWrite,
  broadcastSubmit,
  connectHost,
  createHost,
  connectHostGroup,
  reconnectSsh,
  listHosts,
  listHostGroups,
  onHostsChanged,
  appVersion,
  updateCheck,
  updateInstallAndRestart,
  onUpdateInstall,
  setAppMenu,
  setNotificationDenyLabel,
  onMenuAction,
  onBlockFinalized,
  onBlocksCleared,
  onSessionPromptMode,
  sessionBlocks,
  sessionLineEcho,
  sessionHookExpected,
  sessionShellBoot,
  sessionPromptMode,
  sessionCommand,
  togglePromptMode,
  renderSnippet,
  snippetPlaceholders,
  onSnippetInvite,
  snippetInviteRefuse,
  sshTypedHost,
  type Block,
  type Snippet,
  type SnippetAsk,
  type SnippetInvite,
  type SnippetPlaceholder,
  updateDismiss,
  writeToSession,
  type UpdateStatus,
  type UpdateInstall,
  type BootFailure,
  previousVersionSessions,
  otherInstanceSessions,
  endPreviousSession,
  onPreviousVersionChanged,
  reopenShellTab,
  setSessionProfile,
  type ProfileMode,
  diagnosticModeGet,
} from "./lib/ipc";
import { useDaemonLabels } from "./lib/daemonLabels";
import { bootFailureTitleKey } from "./lib/bootFailure";
import { hiddenApprovalIds as computeHiddenApprovalIds } from "./lib/notifications";
import {
  panelRequestsBySession,
  panelVisibleApprovalIds,
  withoutResolved,
} from "./lib/approvalPanel";
import { basename } from "@/lib/utils";
import {
  accountProfileLogin,
  listAccountProfiles,
  onAccountProfilesChanged,
  resolveAccountProfiles,
  type AccountProfileView,
  type ProfileAccount,
  type ProfileRef,
} from "./lib/accountProfile";
import { loginAccountKey, profileStartDir } from "./lib/accountProfileView";
import {
  agentAccountNotice,
  agentHintKey,
  hintKey,
  profileHint,
  sessionProfileView,
  withoutStaleAgentDismissals,
  workspaceProfileSession,
} from "./lib/profileMode";
import { ProfileChip } from "./components/ProfileChip";
import {
  SESSION_FILTER_KEYS,
  SESSION_FILTER_STATES,
  activeSessionFilterCount,
  folderFilterLabels,
  isRemoveFilterKey,
  searchSidebarGroups,
  sessionFilterState,
  sessionFilterValues,
  showsInFilteredList,
  toggleSessionFilter,
  type SessionFacets,
  type SessionFilterKey,
  type SessionFilters,
} from "./lib/sessionFilters";
import { buildConflictPrompt } from "./lib/conflicts";
import {
  applySessionFromCommand,
  connectingHostIds,
  isFinishedStatus,
  liveSessionsByHost,
  mergeSessionUpdate,
  statusVisual,
  turnElapsedMs,
  upsertSession,
} from "./lib/sessionStatus";
import {
  agentsPanelActionableIds,
  deadAgentsPanels,
  mainColumn,
  subagentInlineApprovals,
} from "./lib/agentsPanel";
import {
  drawerPill,
  drawerTab,
  hasAgentDrawer,
  pendingSubagentApprovals,
  pillOpensTab,
  pillTurn,
  roundProgress,
} from "./lib/agentsDrawer";
import { usePresence } from "./lib/usePresence";
import {
  SPINNER_FRAMES,
  SPINNER_INTERVAL_MS,
  windowTitle,
} from "./lib/windowTitle";
import { gitIconTone } from "./lib/headerGit";
import {
  buildAgentSessionOpts,
  runnerFromCommand,
  type AgentRunnerId,
} from "./lib/agentSession";
import { scheduleAgentReadyPrompt } from "./lib/agentReady";
import {
  mergeLoaded,
  nextBootPoll,
  parseStartupMode,
  shouldPromptNewSession,
  SPLASH_DONE_EVENT,
} from "./lib/startup";
import {
  compactPath,
  dirLabel,
  resolveWorkspaceCwd,
  workspaceMatchDir,
} from "./lib/workspaceCwd";
import { findSessionLocation } from "./lib/sessionLocation";
import type { LaunchPlan } from "./lib/emptySessions";
import { chipText, workspacePorts } from "./lib/services";
import { useSessionPorts } from "./lib/useSessionPorts";
import {
  agentQueueVisibleApprovalIds,
  boardOrder,
  buildRows as buildAgentRows,
  nextAttention,
  wantsAttention,
  agentForWorkspace,
  agentLabelOf,
  observedVisual,
  type SessionPlace,
} from "./lib/agentsBoard";
import {
  computeRects,
  findAncestorSplit,
  layoutLostSession,
  paneCount,
  paneDropAt,
  paneDragAlive,
  zoomedLayout,
  type DividerRect,
  type DropSide,
  type PaneDrop,
  type PaneRect,
} from "./lib/panes";
import {
  DEFAULT_TOOLBAR,
  parseToolbarPref,
  snapshotForDir,
  toolbarBranchChip,
  type ToolbarPref,
} from "./lib/repoSnapshots";
import { Toolbar } from "./components/Toolbar";
import {
  LIVE_DELAY_MS,
  termRect,
  usedFraction,
} from "./components/ActiveBlock";
import { termCovered } from "./lib/liveSeam";
import { SessionBlocks } from "./components/SessionBlocks";
import { sessionBlocksData } from "./lib/sessionBlocks";

/**
 * Intervalo da consulta ao modo do tty, em ms.
 *
 * Só roda com comando em execução. Curto o bastante para acompanhar a troca de
 * canônico para raw no meio de um mesmo comando (o menu do `npm create` abre
 * segundos depois do `Ok to proceed?`), e longo o bastante para não pesar num
 * core que já disputa CPU com os agentes.
 */
const LINE_ECHO_POLL_MS = 200;

/** Piso do painel lateral. Os 240px são a largura fixa da coluna da árvore
 *  (`FilesPanel`, `w-[240px] shrink-0`, que por ser `shrink-0` não cede); o
 *  resto é o mínimo para o conteúdo ao lado dela não virar uma fresta. Abaixo
 *  disso o painel fica menor que o próprio conteúdo e a árvore transborda. */
const SIDE_MIN_PX = 360;
/** Largura dos painéis estreitos (git, docker, túneis). */
const AGENTS_PANEL_WIDTH_PX = 380;
const narrowPanelWidth = (view: string | null, agentsWidth: number) =>
  view?.startsWith("agents:") ? agentsWidth : AGENTS_PANEL_WIDTH_PX;
/** Piso do terminal. Sem ele o arrasto para o outro lado engole a área de
 *  trabalho, que é o problema simétrico e igualmente fácil de provocar. */
const MAIN_MIN_PX = 320;
/** Piso de altura dos panes com o painel de agentes embaixo (split). */
const MAIN_MIN_HEIGHT_PX = 240;
/**
 * A área de conteúdo de um painel, nas coordenadas DELA: o painel inteiro.
 *
 * Terminal e blocos moram dentro de um invólucro por painel que já desconta a
 * linha do TYBA, então medem em % desse invólucro e não da área de painéis.
 * Objeto único e fixo: o `rect` derivado dele compara igual entre renders
 * (`sameRect`), e o fit só roda quando o invólucro muda de tamanho de verdade.
 */
const PANE_BOX = { left: 0, top: 0, width: 100, height: 100 } as const;

/** A metade do alvo que acende ao arrastar um pane para a borda (quadro Z4). */
const DROP_EDGE_STYLE: Record<DropSide, React.CSSProperties> = {
  down: { left: 6, right: 6, bottom: 6, height: "44%" },
  up: { left: 6, right: 6, top: 6, height: "44%" },
  left: { top: 6, bottom: 6, left: 6, width: "44%" },
  right: { top: 6, bottom: 6, right: 6, width: "44%" },
};
/** O nó do Orbit não está no layout do core: não há painel para focar. */
const noFocusPane = async (_pane: PaneId) => {};
/**
 * No canvas o xterm desfaz o zoom dentro de um invólucro com a margem do
 * nó (a mesma do padding do terminal na grade). Sem zoom, o terminal vai
 * como na grade.
 */
const wrapNodeTerminal = (zoom: number | undefined, el: React.ReactNode) =>
  zoom === undefined ? (
    el
  ) : (
    <div className="absolute top-2 right-2.5 bottom-3 left-2.5">{el}</div>
  );
import { handlerCache, withEntry } from "./lib/perSession";
import { useStableCallback } from "./lib/stableProps";
import { mergeBlockHistory } from "./lib/blockHistory";
import { blocksMarkdown, wipesTheScreen } from "./lib/blockText";
import {
  inTextField,
  modeFor,
  pickedBlocks,
  selectBlock,
  type BlockSelection,
} from "./lib/blockSelection";
import { CommandLine } from "./components/CommandLine";
import { RichInput } from "./components/RichInput";
import {
  TerminalPaneContext,
  type TerminalPaneHost,
} from "./components/TerminalPaneHost";
import {
  DEFAULT_RICH_INPUT,
  RICH_INPUT_PREF_KEY,
  parseRichInputPref,
  richInputToAutoOpen,
  richInputToUndismiss,
  richInputVisibility,
  shouldShowRichInput,
  type RichInputPref,
} from "./lib/richInput";
import {
  gridAttention,
  loadWithRetry,
  orbitPanesToPrune,
  orbitPickKey,
} from "./lib/orbitPanes";
import {
  captureState,
  comboOf,
  tabBackRoute,
  DEFAULT_BINDINGS,
  KEY_ACTIONS,
  formatCombo,
  parseBindings,
  bindingOverrides,
  BINDINGS_PREF_KEY,
  isTextSelectionCombo,
  launchEditorRoute,
  type LaunchEditorPath,
  type LaunchDraftAction,
  allowedUnderOrbit,
  isTerminalAction,
  isPaneResizeChord,
  isTabDigitChord,
  swapHintLabel,
  paneZoomRoute,
  type Bindings,
  type KeyAction,
} from "./lib/keys";
import {
  LAUNCH_EDITOR_PALETTE_MODES,
  PALETTE_MODES,
  type PaletteMode,
} from "./lib/paletteMode";
import {
  buildMenuSpec,
  isMenuExtraId,
  type MenuExtraId,
} from "./lib/appMenu";
import {
  adoptQueriedCommand,
  paneLine,
  type PaneLine,
  programName,
  swallowsArrow,
  PROMPT_MODE_PREF_KEY,
  promptModeEnabled,
} from "./lib/commandLine";
import {
  INITIAL_TRANSPORT,
  isIntegratedSession,
  nextTransport,
  paneNotice,
  remoteAgentNotice,
  sidebarChips,
  toolbarChips,
} from "./lib/remoteSession";
import { changelogUrl } from "./lib/changelog";
import { docsUrl, REPO_URL } from "./lib/links";
import {
  type ClipboardDelivery,
  flattenPaste,
  openExternalUrl,
  readClipboardPaste,
  pasteKeyRoute,
  routePaste,
  sanitizePaste,
  writeClipboardText,
} from "./lib/clipboard";
import {
  getTerm,
  isTermFocused,
  suppressNativePaste,
  type TerminalPasteDetail,
} from "./lib/termRegistry";
import { HoverCard, HoverCardTrigger } from "@/components/ui/hover-card";
import { Kbd, Shortcut } from "@/components/ui/kbd";
import { shellBootStep, shellIsBooting, showsBootLoader, type ShellBoot } from "./lib/loading";
import {
  SIDEBAR_DEFAULT_WIDTH,
  SIDEBAR_WIDTH_KEY,
  parseSidebarWidth,
  sidebarDragWidth,
} from "./lib/sidebarWidth";

const EMPTY_LAYOUT: LayoutState = { workspaces: [], active_workspace: null };
type MenuParts = {
  Item: ElementType;
  Separator: ElementType;
  Sub: ElementType;
  SubTrigger: ElementType;
  SubContent: ElementType;
};

const DROPDOWN_MENU_PARTS: MenuParts = {
  Item: DropdownMenuItem,
  Separator: DropdownMenuSeparator,
  Sub: DropdownMenuSub,
  SubTrigger: DropdownMenuSubTrigger,
  SubContent: DropdownMenuSubContent,
};

const CONTEXT_MENU_PARTS: MenuParts = {
  Item: ContextMenuItem,
  Separator: ContextMenuSeparator,
  Sub: ContextMenuSub,
  SubTrigger: ContextMenuSubTrigger,
  SubContent: ContextMenuSubContent,
};

const DETAILS_PREF_KEY = "pref.sidebar_details";
const DETAILS_OVERRIDES_KEY = "pref.session_details";
const TOOLBAR_PREF_KEY = "pref.toolbar";
const WORKTREE_DEFAULT_KEY = "pref.worktree_default";
const FOCUS_HUD_KEY = "pref.focus_hud";
const REVIEW_AGENT_KEY = "pref.review_agent";
const DEFAULT_REVIEW_AGENT = "claude";
const ACCOUNT_NAME_KEY = "pref.account_name";
const FONT_SIZE_KEY = "pref.code.font_size";
const LINE_HEIGHT_KEY = "pref.code.line_height";
const SHOW_CONTAINERS_KEY = "pref.code.show_containers";
const GIT_STATUS_KEY = "pref.git_status";
const SHELL_INTEGRATION_KEY = "pref.shell_integration";
const STARTUP_KEY = "pref.startup";

function runnerLabel(kind: SessionKind): string | null {
  if (kind.type !== "agent") return null;
  if (kind.runner === "claude_code") return "claude";
  if (kind.runner === "codex") return "codex";
  if (kind.runner === "opencode") return "opencode";
  return kind.runner.custom;
}

function isConfigWorkspace(w: Workspace): boolean {
  return w.tabs.length > 0 && w.tabs.every((t) => t.view === "settings");
}

function isConnectionsWorkspace(w: Workspace): boolean {
  return w.tabs.length > 0 && w.tabs.every((t) => t.view === "connections");
}

function isWorktreesWorkspace(w: Workspace): boolean {
  return w.tabs.length > 0 && w.tabs.every((t) => t.view === "workspace");
}

function isStatsWorkspace(w: Workspace): boolean {
  return w.tabs.length > 0 && w.tabs.every((t) => t.view === "stats");
}

function isAgentBoardWorkspace(w: Workspace): boolean {
  return w.tabs.length > 0 && w.tabs.every((t) => t.view === "agent-board");
}

const AGENT_COMMAND = /^\s*(?:\S*\/)?(claude|codex|gemini)\b/;

function agentFromCommand(command: string | null): string | null {
  if (!command) return null;
  return AGENT_COMMAND.exec(command)?.[1] ?? null;
}

/** Badge amarelo do Muriki (`mk-sb-badge`): contagem que pede você. */
function SidebarBadge({ count }: { count: number }) {
  return (
    <span className="ml-auto grid h-[18px] min-w-[18px] place-items-center rounded-full bg-tyba-amber-fill px-[5px] text-[11px] font-bold text-[var(--tyba-on-spark,color-mix(in_srgb,var(--tyba-amber-fill)_16%,black))]">
      {count > 9 ? "9+" : count}
    </span>
  );
}

/**
 * Item de navegação da barra lateral (`mk-sb-item` do quadro Sidebar): ícone,
 * rótulo, tecla ou badge à direita. Aceso = o cartão branco do item ativo,
 * com o ícone azul. Fechada (trilho), sobra o ícone com o tooltip.
 */
function SidebarItem({
  open,
  active = false,
  icon,
  label,
  kbd,
  badge = 0,
  onClick,
  ariaLabel,
}: {
  open: boolean;
  active?: boolean;
  icon: React.ReactNode;
  label: string;
  kbd?: string;
  badge?: number;
  onClick: () => void;
  ariaLabel?: string;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          onClick={onClick}
          aria-label={ariaLabel ?? label}
          aria-pressed={active}
          className={`relative flex h-9 shrink-0 items-center gap-3 rounded-[8px] text-[14px] transition-colors ${
            open ? "px-3" : "justify-center px-0"
          } ${
            active
              ? "tyba-pill-on font-semibold text-tyba-text"
              : "text-tyba-text-muted hover:bg-tyba-raised/50 hover:text-tyba-text"
          }`}
        >
          <span className={`flex shrink-0 ${active ? "text-tyba-blue" : ""}`}>{icon}</span>
          {open && (
            <>
              <span className="min-w-0 flex-1 truncate text-left">{label}</span>
              {badge > 0 ? (
                <SidebarBadge count={badge} />
              ) : (
                kbd && (
                  <span className="ml-auto font-mono text-[11px] font-normal text-tyba-text-faint">
                    {kbd}
                  </span>
                )
              )}
            </>
          )}
          {!open && badge > 0 && (
            <span aria-hidden className="absolute right-1 top-1 size-1.5 rounded-full bg-tyba-amber-fill" />
          )}
        </button>
      </TooltipTrigger>
      {!open && (
        <TooltipContent side="right" className="flex items-center gap-2">
          {label}
          {kbd && <span className="font-mono text-tyba-text-faint">{kbd}</span>}
        </TooltipContent>
      )}
    </Tooltip>
  );
}

// Ordem do quadro SessionMenu (azul, amarelo, verde, vermelho, violeta);
// ciano e magenta por último, só fora do claro do TYBA.
const SESSION_COLORS = [
  "blue",
  "amber",
  "green",
  "red",
  "violet",
  "cyan",
  "magenta",
];

/** No claro do TYBA o ciano é o azul e o magenta é o vermelho. */
const LIGHT_REPEATED_COLORS = new Set(["cyan", "magenta"]);

/** A cor como mancha (amostra, quadradinho do grupo): o tom de preenchimento
 *  quando o tema tem um (no claro, o amarelo #fdce04 em vez do âmbar de
 *  texto); fora dele, a cor de sempre. */
const colorFill = (c: string) => `var(--tyba-${c}-fill, var(--tyba-${c}))`;

const copyText = (text: string) => {
  void navigator.clipboard?.writeText(text).catch(() => {});
};

type SidebarMode = "open" | "rail" | "hidden";

const SIDEBAR_WIDTH: Record<SidebarMode, number> = {
  open: 272,
  rail: 44,
  hidden: 0,
};

/** Listras do header só no build de dev (ver o `<header>` do App). */
// O preview do navegador (`preview.html`) fotografa a tela para comparar com
// o quadro: sem as listras do dev.
const DEV_HEADER_STYLE: React.CSSProperties | undefined =
  import.meta.env.DEV && !location.pathname.endsWith("/preview.html")
  ? {
      backgroundImage:
        // Borda em degradê (desfocada), não corte seco: presente sem pesar.
        "repeating-linear-gradient(-45deg, transparent 0, color-mix(in srgb, var(--tyba-text) 5%, transparent) 7px, transparent 14px, transparent 26px)",
    }
  : undefined;

/** O tempo do turno no cabeçalho do painel ("em andamento · 1m 12s",
 *  quadro ShellSplit). Componente próprio: só ele anda de segundo em
 *  segundo, não o App. */
function PaneTurnTime({ session }: { session: Session }) {
  const now = useNow(turnElapsedMs(session, 0) !== null);
  const ms = turnElapsedMs(session, now);
  return ms === null ? null : <>{` · ${formatElapsed(ms)}`}</>;
}

/** "01:12", "1:02:05": o relógio do FocusHUD. */
const hudClock = (ms: number): string => {
  const total = Math.floor(ms / 1000);
  const two = (n: number) => String(n).padStart(2, "0");
  const [h, m, s] = [Math.floor(total / 3600), Math.floor(total / 60) % 60, total % 60];
  return h > 0 ? `${h}:${two(m)}:${two(s)}` : `${two(m)}:${two(s)}`;
};

/** O FocusHUD do turno que roda no painel ativo (quadro Main): tempo do
 *  turno sem as pausas, agente · prompt, pausar (SIGSTOP no core, só agente
 *  aberto pelo TYBA e fora do Windows) e encerrar (Esc, como o dono). Tudo
 *  do core; componente próprio para só ele andar de segundo em segundo. */
function PaneFocusHud({ session, agent }: { session: Session; agent: string }) {
  const { t } = useTranslation();
  const paused = session.paused_at_ms != null;
  const now = useNow(!paused);
  const ms = turnElapsedMs(session, now);
  if (ms === null) return null;
  const fail = (e: unknown) => toastError(t("focusHudFailed"), e);
  return (
    <FocusHUD
      className="pointer-events-auto"
      time={hudClock(ms)}
      task={session.turn_prompt ? `${agent} · ${session.turn_prompt}` : agent}
      paused={paused}
      onPause={
        !IS_WINDOWS && session.kind.type === "agent"
          ? () => void agentPause(session.id, !paused).catch(fail)
          : undefined
      }
      onStop={() => void agentStopTurn(session.id).catch(fail)}
    />
  );
}

/** Ícones do header no Orbit, na ordem do terminal (quadro Header). */
const ORBIT_HEADER_PANELS: readonly PanelKind[] = ["history", "docker", "services", "git"];

function IconAction({
  label,
  shortcut,
  onClick,
  disabled = false,
  children,
}: {
  label: string;
  shortcut?: string;
  onClick?: () => void;
  /** Sem efeito agora: `aria-disabled` (não `disabled`) para o tooltip seguir dizendo por quê. */
  disabled?: boolean;
  children: React.ReactNode;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          variant="ghost"
          size="icon"
          onClick={disabled ? undefined : onClick}
          aria-label={label}
          aria-disabled={disabled || undefined}
          className={`size-[34px] rounded-[10px] text-tyba-text-muted ${
            disabled ? "cursor-not-allowed opacity-40 hover:bg-transparent" : "hover:text-tyba-text"
          }`}
        >
          {children}
        </Button>
      </TooltipTrigger>
      <TooltipContent side="bottom" className="flex items-center gap-2">
        {label}
        {shortcut && <Shortcut combo={shortcut} />}
      </TooltipContent>
    </Tooltip>
  );
}

/**
 * Shim v2, Track C (tech-spec §7): o que `detectedBySession` guarda por
 * sessão. `hosting`/`jailed` chegam junto do `detected` (evento ou probe sob
 * demanda, mesma forma — ver `AgentDetectedPayload`) e nunca são persistidos
 * à parte: são derivados a cada leitura, e viajam sempre COM a identidade do
 * processo a que pertencem.
 */
type DetectedAgentState = DetectedAgent & {
  hosting: boolean;
  jailed: boolean;
  suggestPlugin: boolean;
};

const withHostingState = (p: AgentDetectedPayload): DetectedAgentState | null =>
  p.detected
    ? {
        ...p.detected,
        hosting: p.hosting,
        jailed: p.jailed,
        suggestPlugin: p.suggest_plugin ?? false,
      }
    : null;

/** Shim v2 (tech-spec §9): flag local de "já mostrou o toast de introdução",
 * uma vez por usuário. Durabilidade local — pior caso de perder o flag
 * (reinstall, limpar dados do app) é mostrar o toast de novo, nunca um gate
 * a menos: não é decisão de segurança. */
const HOSTING_INTRO_TOAST_SEEN_KEY = "tyba.shim-v2-hosting-intro-seen";

/** Descobre um painel recém-dividido a partir de `from` (um `inset` do lado
 *  do vizinho), no mesmo tempo e curva do deslize dos painéis. */
function revealPane(el: HTMLElement, from: string) {
  el.style.animation = "none";
  el.animate([{ clipPath: from }, { clipPath: "inset(0 0 0 0)" }], {
    duration: 280,
    easing: "cubic-bezier(0.16, 1, 0.3, 1)",
  });
}

/** "Não avisar em <host>" da faixa do guarda-corpo parcial (decisão 10 do
 * R2). A mesma chave do `guard_quiet_key` do core, que a esquece quando o
 * destino do Host muda. */
const remoteGuardQuietKey = (hostId: string) => `pref.remote_guard_quiet.${hostId}`;
// A faixa verde já vista naquele host (S1): conjunto próprio, à parte do
// "Não avisar" âmbar; o core a esquece junto quando o destino muda.
const remoteGuardHookedSeenKey = (hostId: string) =>
  `pref.remote_guard_hooked_seen.${hostId}`;

/** Fora do mouse, do teclado e do foco (o React 18 não tipa `inert`). */
const inertWhen = (on: boolean) => (on ? { inert: "" } : {});

/** O foco está num campo de texto do editor de launch config. */
function inLaunchEditorField(): boolean {
  const el = document.activeElement;
  return inTextField(el) && el?.closest("[data-launch-editor]") != null;
}

export default function App() {
  const { t, i18n } = useTranslation();
  const [sessions, setSessions] = useState<Session[]>([]);
  const [layout, setLayout] = useState<LayoutState>(EMPTY_LAYOUT);
  const [subagentsBySession, setSubagentsBySession] = useState<
    Map<SessionId, SubagentSnapshot>
  >(() => new Map());
  // Gaveta Fila/Agentes de cada sessão (aberta, aba do dono): o core decide.
  const [drawers, setDrawers] = useState<Map<SessionId, DrawerState>>(
    () => new Map(),
  );
  const [detectedBySession, setDetectedBySession] = useState<
    Map<SessionId, DetectedAgentState>
  >(() => new Map());
  // Veredito do core sobre retomar a conversa nativa de uma sessão de agente
  // morta. `undefined` = ainda não perguntado; o convite só nasce do `true`.
  const [resumableAgents, setResumableAgents] = useState<
    Map<SessionId, boolean>
  >(() => new Map());
  const [dismissedResumeInvites, setDismissedResumeInvites] = useState<
    Set<SessionId>
  >(() => new Set());
  // D6: abas cuja sessão segue rodando num daemon de versão anterior. Quem
  // decide é o core; aqui só a marca e o clique em "Encerrar".
  const [previousTabs, setPreviousTabs] = useState<Set<SessionId>>(
    () => new Set(),
  );
  // D7 (c): abas cuja sessão segue aberta em outro TYBA. Quem decide é o
  // core, no boot; aqui só a faixa, sem reabrir nem retomar.
  const [elsewhereTabs, setElsewhereTabs] = useState<Set<SessionId>>(
    () => new Set(),
  );
  useEffect(() => {
    let cancelled = false;
    void otherInstanceSessions()
      .then((ids) => {
        if (!cancelled) setElsewhereTabs(new Set(ids));
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, []);
  // O "Encerrar" que não matou a sessão lá: o erro fica na faixa da aba.
  const [previousErrors, setPreviousErrors] = useState<
    Map<SessionId, string>
  >(() => new Map());
  const endPrevious = useCallback(
    (sessionId: SessionId) => {
      endPreviousSession(sessionId)
        .then(() =>
          setPreviousErrors((prev) => {
            if (!prev.has(sessionId)) return prev;
            const next = new Map(prev);
            next.delete(sessionId);
            return next;
          }),
        )
        .catch((e) =>
          setPreviousErrors((prev) =>
            new Map(prev).set(sessionId, translateError(e, t)),
          ),
        );
    },
    [t],
  );
  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;
    void previousVersionSessions()
      .then((ids) => {
        if (!cancelled) setPreviousTabs(new Set(ids));
      })
      .catch(() => {});
    void onPreviousVersionChanged((ids) => {
      if (!cancelled) setPreviousTabs(new Set(ids));
    }).then((un) => {
      if (cancelled) un();
      else unlisten = un;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);
  // Entrega C, F2/F3: a faixa de auth de RUNTIME (fase preflight vira toast,
  // não entra aqui -- ver o listener de `agent://auth-alert`). Some da tela
  // por dois caminhos: dispensa manual (`dismissAuthAlert`) ou a sessão
  // voltar a `running` -- o mesmo "recovery" que zera o dedupe no core.
  const [runtimeAuthAlerts, setRuntimeAuthAlerts] = useState<
    Map<SessionId, AuthAlertKind>
  >(() => new Map());
  // Quantas vezes o core re-subiu um processo NESTE mesmo id de sessão. Entra na
  // `key` do TerminalView: sem isso o xterm continuaria montado sobre um PTY que
  // não existe mais, sem reatar no novo e sem nunca receber saída.
  const [paneEpochs, setPaneEpochs] = useState<Map<SessionId, number>>(
    () => new Map(),
  );
  const [sidebar, setSidebar] = useState<SidebarMode>("open");
  // Largura da barra aberta; sobrevive ao ⌘B e ao arrasto que oculta.
  const [sidebarWidth, setSidebarWidth] = useState(SIDEBAR_DEFAULT_WIDTH);
  const [agentsWidth, setAgentsWidth] = useState(AGENTS_SIDE_DEFAULT_WIDTH);
  const [agentsHeight, setAgentsHeight] = useState(AGENTS_BELOW_DEFAULT_HEIGHT);
  const [detailsPref, setDetailsPref] = useState<DetailsPref>("on");
  const [detailOverrides, setDetailOverrides] = useState<
    Record<string, DetailsPref>
  >({});
  const [bindings, setBindings] = useState<Bindings>(DEFAULT_BINDINGS);
  const [accountName, setAccountName] = useState("");
  const [sessionQuery, setSessionQuery] = useState("");
  const [sessionFilters, setSessionFilters] = useState<SessionFilters>({});
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteMode, setPaletteMode] = useState<PaletteMode>("actions");
  const [newSessionOpen, setNewSessionOpen] = useState(false);
  const [newSessionIsolate, setNewSessionIsolate] = useState(false);
  const [worktreeDir, setWorktreeDir] = useState<string | null>(null);
  // O modo de perfil escolhido no ⌘T antes de "Isolar em git worktree": vai
  // até a sessão do worktree.
  const [worktreeProfileMode, setWorktreeProfileMode] = useState<ProfileMode | undefined>(undefined);
  const [worktreeDefault, setWorktreeDefault] = useState(false);
  const [focusHud, setFocusHud] = useState(false);
  const [launchConfigs, setLaunchConfigs] = useState<LaunchConfig[]>([]);
  const [launchDraft, setLaunchDraft] =
    useState<LaunchConfigDraftState | null>(null);
  const launchActionRef = useRef<
    ((action: LaunchDraftAction, tabIndex?: number) => void) | null
  >(null);
  // Com o editor de launch config aberto a grade fica escondida atrás dele.
  // O guarda único: todo caminho que mexe nela pergunta aqui, e a regra é a
  // `launchEditorRoute`.
  const launchEditing = launchDraft !== null;
  const launchBlocks = useCallback(
    (path: LaunchEditorPath) => launchEditing && launchEditorRoute(path).to === "blocked",
    [launchEditing],
  );
  // Para os "ir para a sessão" (avisos, Inbox): recusa dizendo por quê.
  const launchRefuses = useCallback(
    (path: LaunchEditorPath) => {
      if (!launchBlocks(path)) return false;
      pushToast({ title: t("launchEditorBusy"), detail: t("launchEditorBusyDetail") });
      return true;
    },
    [launchBlocks, t],
  );
  const agentReadyCancels = useRef<Map<string, () => void>>(new Map());
  const [agentReadyWarnings, setAgentReadyWarnings] = useState<
    Record<SessionId, boolean>
  >({});

  const [launchPrefills, setLaunchPrefills] = useState<
    Record<SessionId, string>
  >({});

  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let disposed = false;
    void onLaunchConfigPrefill(({ session_id, prompt, submit }) => {
      const prefill = () => {
        setLaunchPrefills((prev) => ({ ...prev, [session_id]: prompt }));
        setRichInputOpened((prev) => new Set(prev).add(session_id));
      };
      if (!submit) {
        prefill();
        return;
      }
      // Slot de shell com "rodar ao abrir": o mesmo Enter da linha do TYBA,
      // que espera o editor de linha do shell recém-aberto. Comando pela
      // metade ou falha cai no prefill: o comando fica à vista, sem rodar.
      void submitShellLine(session_id, prompt)
        .then((outcome) => {
          if (outcome === "incomplete") prefill();
        })
        .catch(prefill);
    }).then((un) => {
      if (disposed) un();
      else unlisten = un;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const refreshLaunchConfigs = useCallback(() => {
    void listLaunchConfigs()
      .then(setLaunchConfigs)
      .catch(() => setLaunchConfigs([]));
  }, []);

  useEffect(() => {
    if (!paletteOpen) return;
    refreshLaunchConfigs();
  }, [paletteOpen, refreshLaunchConfigs]);

  const newLaunchConfig = useCallback(() => {
    const slotId = crypto.randomUUID();
    setLaunchDraft({
      name: "",
      repoRoot: "",
      slots: [
        {
          id: slotId,
          name: "slot-1",
          kind: { type: "shell" },
          cwd_rel: null,
          isolate: false,
          initial_prompt: null,
        },
      ],
      tabs: [
        {
          id: crypto.randomUUID(),
          title: null,
          root: { type: "leaf", id: crypto.randomUUID(), slot_id: slotId },
        },
      ],
    });
  }, []);

  const editLaunchConfig = useCallback(
    (id: LaunchConfigId) => {
      const config = launchConfigs.find((c) => c.id === id);
      if (!config) return;
      setLaunchDraft({
        id: config.id,
        name: config.name,
        repoRoot: config.repo_root,
        slots: config.slots,
        tabs: config.tabs,
      });
    },
    [launchConfigs],
  );

  const removeLaunchConfig = useCallback(
    async (id: LaunchConfigId) => {
      const config = launchConfigs.find((c) => c.id === id);
      const confirmed = await requestConfirm({
        title: t("launchDeleteConfirm", { name: config?.name ?? "" }),
        confirmLabel: t("launchDelete"),
        destructive: true,
      });
      if (!confirmed) return;
      try {
        await deleteLaunchConfig(id);
        await refreshLaunchConfigs();
      } catch (e) {
        toastError(t("launchDeleteFailed"), e);
      }
    },
    [launchConfigs, refreshLaunchConfigs, t],
  );

  const saveWorkspaceAsLaunchConfig = useCallback(async () => {
    try {
      const seed = await launchConfigSeed();
      setLaunchDraft({
        name: seed.name,
        repoRoot: seed.repo_root,
        slots: seed.slots,
        tabs: seed.tabs,
      });
    } catch (e) {
      toastError(t("launchNeedsRepo"), e);
    }
  }, [t]);

  const applyLaunchConfigById = useCallback(
    async (id: LaunchConfigId) => {
      const config = launchConfigs.find((c) => c.id === id);
      try {
        const applied = await applyLaunchConfig(id, 100, 30);
        if (applied.failures.length > 0) {
          pushToast({
            tone: "warning",
            title: t("launchAppliedWithFailures", {
              name: config?.name ?? "",
              count: applied.failures.length,
            }),
            detail: applied.failures
              .map((f) => `${f.slot}: ${f.message}`)
              .join("; "),
          });
        }
      } catch (e) {
        toastError(t("launchApplyFailed"), e);
      }
    },
    [launchConfigs, t],
  );

  const openNewSession = useCallback(
    (isolate?: boolean) => {
      setNewSessionIsolate(isolate ?? worktreeDefault);
      setNewSessionOpen(true);
    },
    [worktreeDefault],
  );
  const [searchOpen, setSearchOpen] = useState(false);
  const [altScreens, setAltScreens] = useState<Record<string, boolean>>({});
  const [promptModes, setPromptModes] = useState<Record<string, boolean>>({});
  // O listener de comando é assinado uma vez por sessão; sem ref ele leria o
  // modo do primeiro render para sempre.
  const promptModesRef = useRef<Record<string, boolean>>({});
  promptModesRef.current = promptModes;
  const [promptModePref, setPromptModePref] = useState(false);
  /**
   * O que foi digitado e não enviado, por sessão.
   *
   * Cada painel tem a própria linha, e trocar o foco não a remonta. Mas ela
   * remonta quando o painel sai da tela (troca de aba) e ao voltar de um app
   * de tela cheia, e o rascunho ia junto: meio comando escrito, uma ida a
   * outra aba, e ele sumia sem aviso. Nunca vai para o disco.
   *
   * `ref` e não estado: ninguém lê isto durante o render, só a próxima
   * montagem da caixa. Como estado, cada tecla digitada re-renderizaria o
   * `App` inteiro para guardar um valor que ninguém está olhando.
   */
  const drafts = useRef<Record<string, string>>({});
  // Estável de propósito: como seta inline, ela seria uma função nova a cada
  // render do `App`, e o efeito que guarda o rascunho re-rodaria junto —
  // trabalho por tecla digitada para escrever o mesmo valor de novo.
  const rememberDraft = useCallback((id: SessionId, text: string) => {
    drafts.current[id] = text;
  }, []);
  // As linhas já enviadas de um comando em continuação (`ls \`), por sessão e
  // pelo mesmo motivo do rascunho: sobreviver à remontagem da caixa. Só em
  // memória, como o rascunho.
  const pendings = useRef<Record<string, string[]>>({});
  const rememberPending = useCallback((id: SessionId, lines: string[]) => {
    pendings.current[id] = lines;
  }, []);
  /**
   * Sessões que subiram com o hook do TYBA injetado.
   *
   * Separado de `promptModes` porque as duas perguntas são diferentes:
   * `promptModes` é o que o shell RELATOU, e ausente ali significa "ainda não
   * relatou". Aqui é se ele algum dia vai relatar — a integração só existe
   * para `bash` e `zsh`. Sem essa distinção, um `fish` fica para sempre com a
   * linha do TYBA na tela dizendo "Carregando o shell…".
   */
  const [hookExpected, setHookExpected] = useState<Record<string, boolean>>({});
  /** O shell e o rc de cada sessão local subindo: a etapa da linha em espera. */
  const [shellBoots, setShellBoots] = useState<Record<string, ShellBoot | null>>({});
  const [blocks, setBlocks] = useState<Record<string, Block[]>>({});
  // Lido por handler de clique e de tecla; num deles é `window`, e reassinar o
  // listener a cada bloco que chega seria trabalho por nada.
  const blocksRef = useRef<Record<string, Block[]>>({});
  blocksRef.current = blocks;
  const [snippetPrompt, setSnippetPrompt] = useState<{
    snippet: Snippet;
    placeholders: SnippetPlaceholder[];
    /** O painel que pediu o snippet. Ver `pickSnippet`. */
    sessionId: SessionId;
  } | null>(null);
  // Snippet com segredo (quadro D2): o diálogo mascarado, e o core roda.
  const [snippetAsk, setSnippetAsk] = useState<{
    ask: SnippetAsk;
    sessionId: SessionId;
    /** A linha do Enter, quando veio do alias; `null` pela paleta. */
    line: string | null;
    done?: () => void;
  } | null>(null);
  // "Salvar como snippet" (quadro B): o comando do bloco ou do histórico.
  const [saveSnippetFor, setSaveSnippetFor] = useState<{
    command: string;
    sessionId: SessionId | null;
  } | null>(null);
  // O convite do curl repetido (quadro A), por sessão. Quem decide é o core.
  const [snippetInvites, setSnippetInvites] = useState<
    Record<SessionId, SnippetInvite>
  >({});
  const [pastePrompt, setPastePrompt] = useState<TerminalPasteDetail | null>(
    null,
  );
  const [repoSnapshots, setRepoSnapshots] = useState<
    Record<string, RepoSnapshot>
  >({});
  const [toolbarPref, setToolbarPref] = useState<ToolbarPref>(DEFAULT_TOOLBAR);
  const [richInputPref, setRichInputPref] =
    useState<RichInputPref>(DEFAULT_RICH_INPUT);
  const [richInputOpened, setRichInputOpened] = useState<Set<string>>(
    () => new Set(),
  );
  const [richInputDismissed, setRichInputDismissed] = useState<Set<string>>(
    () => new Set(),
  );
  const [richInputFocusNonce, setRichInputFocusNonce] = useState(0);
  const [richInputRegexInvalid, setRichInputRegexInvalid] = useState(false);
  const [editorPref, setEditorPref] = useState("");
  const [reviewAgent, setReviewAgent] = useState(DEFAULT_REVIEW_AGENT);
  const richInputFocused = useRef(false);
  const richInputAutoOpened = useRef<Set<string>>(new Set());
  const dismissedCommand = useRef<Record<string, string | null>>({});
  // Sessões fora da grade que mostram o painel da aba Terminal: o nó
  // Terminal do Orbit (ver `TerminalPaneHost`). Contador por montagem.
  const [orbitPanes, setOrbitPanes] = useState<Record<string, number>>({});
  const orbitPanesRef = useRef(orbitPanes);
  orbitPanesRef.current = orbitPanes;
  const [showGitStatus, setShowGitStatus] = useState(true);
  const [shellIntegration, setShellIntegration] = useState(true);
  const [startup, setStartup] = useState<StartupMode>("resume");
  const [menuWorkspace, setMenuWorkspace] = useState<string | null>(null);
  const [prompt, setPrompt] = useState<{
    kind: "rename" | "group";
    ws: Workspace;
  } | null>(null);
  const [pendingGroup, setPendingGroup] = useState<string | null>(null);
  /** "Renomear janela…" (item 21, Q3): duplo clique no nome, menu e paleta. */
  const [renamingWindow, setRenamingWindow] = useState(false);
  const [showContainers, setShowContainers] = useState(false);
  const [dockerUp, setDockerUp] = useState(true);
  const [dockerRunning, setDockerRunning] = useState(0);
  const [theme, setTheme] = useState<ThemeMode>(getThemeMode);
  const [approvals, setApprovals] = useState<ApprovalRequest[]>([]);
  const sessionPorts = useSessionPorts();
  const [inboxOpen, setInboxOpen] = useState(false);
  const [inboxBadge, setInboxBadge] = useState(0);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const [version, setVersion] = useState("");
  const [update, setUpdate] = useState<UpdateStatus | null>(null);
  const [updateInstall, setUpdateInstall] = useState<UpdateInstall | null>(null);
  const applyUpdate = useCallback((status: UpdateStatus | null) => {
    setUpdate(status);
    if (status) setUpdateInstall((prev) => newerInstall(prev, status.install));
  }, []);

  useEffect(() => {
    void appVersion()
      .then(setVersion)
      .catch(() => {});
  }, []);
  // F2: o download em fundo (onde o core instala no clique) avisa quando fica
  // pronto ou falha. O check sai depois do `listen`: um evento que saísse
  // antes de o front escutar vem na resposta dele.
  useEffect(
    () =>
      listenThenRead(
        () =>
          onUpdateInstall((next) => setUpdateInstall((prev) => newerInstall(prev, next))),
        () =>
          void updateCheck()
            .then(applyUpdate)
            .catch(() => {}),
      ),
    [applyUpdate],
  );
  const booted = useRef(false);

  // A decisão nasce em dois pontos — no snapshot, quando ele já vem pronto, e
  // no `app://ready`, quando não vinha — e vale uma vez só. O ref é o que
  // garante a unicidade; `shouldPromptNewSession` é quem decide.
  //
  // Janela separada (item 21, Q2): o que conta são as sessões DESTA janela —
  // a ⌘⇧N nasce vazia com sessões nas outras, e abre o seletor como o app
  // já faz com zero sessões. Quem diz quais são é o core (`windows_state`).
  const promptNewSessionIfEmpty = useCallback(
    (ready: boolean, workspaces: number) => {
      if (booted.current) return;
      void (async () => {
        const view = ready && workspaces > 0 ? await windowsState().catch(() => null) : null;
        const count = sessionCountForPrompt(workspaces, view);
        const prompted = booted.current;
        if (!shouldPromptNewSession({ ready, workspaces: count, prompted })) return;
        booted.current = true;
        setNewSessionOpen(true);
      })();
    },
    [],
  );

  // Janela separada (item 21): a vista que o core manda a ESTA janela — as
  // sessões da lateral, as janelas abertas e o dono de cada sessão. O evento
  // primeiro, a leitura depois: uma mudança entre os dois não se perde.
  const [windowView, setWindowView] = useState<WindowsView | null>(null);
  useEffect(
    () =>
      listenThenRead(
        () => onWindowsChanged(setWindowView),
        () =>
          void windowsState()
            .then(setWindowView)
            .catch(() => {}),
      ),
    [],
  );
  const headerName = headerWindowName(windowView);

  // Fechar esta janela com sessões vivas (item 21, Q5): o core segura o
  // fechamento e pergunta por aqui. "Cancelar" não chama nada.
  const [windowCloseAsk, setWindowCloseAsk] = useState<WindowClosePlan | null>(null);
  useEffect(
    () =>
      listenThenRead(
        () => onWindowCloseAsked(setWindowCloseAsk),
        () => {},
      ),
    [],
  );

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const track = (p: Promise<() => void>) => {
      void p.then((un) => (disposed ? un() : unlisteners.push(un)));
    };
    // Listeners primeiro: eventos que chegam antes do snapshot viram deltas
    // sobre ele (união por id no requested; filtro no resolved), em vez de
    // serem sobrescritos por listApprovals().
    track(
      onApprovalRequested((request) =>
        setApprovals((prev) =>
          prev.some((p) => p.id === request.id) ? prev : [...prev, request],
        ),
      ),
    );
    track(
      onApprovalResolved(({ id }) =>
        setApprovals((prev) => withoutResolved(prev, id)),
      ),
    );
    listApprovals()
      .then((pending) => {
        if (disposed) return;
        setApprovals((prev) => {
          const seen = new Set(prev.map((p) => p.id));
          return [...prev, ...pending.filter((p) => !seen.has(p.id))];
        });
      })
      .catch(() => {});
    return () => {
      disposed = true;
      unlisteners.forEach((un) => un());
    };
  }, []);

  const paletteModes = launchEditing ? LAUNCH_EDITOR_PALETTE_MODES : PALETTE_MODES;
  const openPalette = useCallback(
    (mode: PaletteMode) => {
      setPaletteMode(paletteModes.includes(mode) ? mode : "actions");
      setPaletteOpen(true);
    },
    [paletteModes],
  );

  const changeTheme = useCallback((next: ThemeMode) => {
    setThemeMode(next);
    setTheme(next);
  }, []);

  useEffect(() => onThemeModeChange(setTheme), []);

  const activeWorkspace = useMemo(
    () =>
      layout.workspaces.find((w) => w.id === layout.active_workspace) ?? null,
    [layout],
  );

  const activeTab = useMemo(
    () =>
      activeWorkspace?.tabs.find((tab) => tab.id === activeWorkspace.active_tab) ??
      null,
    [activeWorkspace],
  );

  // As abas vão na barra (opção G) nas mesmas telas em que a faixa aparecia:
  // as de tela cheia (Configurações, Conexões…) não têm abas para mostrar.
  const tabsInBar =
    !!activeWorkspace &&
    activeWorkspace.tabs.length > 0 &&
    activeTab?.view !== "settings" &&
    activeTab?.view !== "connections" &&
    activeTab?.view !== "stats" &&
    activeTab?.view !== "agent-board";

  const activeId = useMemo(
    () =>
      activeTab?.root && activeTab.active_pane
        ? paneSession(activeTab.root, activeTab.active_pane)
        : null,
    [activeTab],
  );

  // Sessão dona dos arquivos do que está em foco: o pane ativo; numa aba de
  // editor/diff, a dona dela; numa aba de logs, o primeiro terminal do
  // workspace. É o alvo do ⌘⇧E e da busca de arquivos da paleta.
  const fileSessionId = useMemo(() => {
    if (activeId) return activeId;
    const content = parseContentView(activeTab?.view);
    if (content && content.kind !== "container-logs") return content.session;
    for (const tab of activeWorkspace?.tabs ?? []) {
      if (tab.root) return leafSessions(tab.root)[0] ?? null;
    }
    return null;
  }, [activeId, activeTab, activeWorkspace]);

  const searchFilesForPalette = useCallback(
    (query: string): Promise<FileSearchResult> =>
      fileSessionId
        ? filesSearch(fileSessionId, query)
        : Promise.resolve({ paths: [], truncated: false }),
    [fileSessionId],
  );

  const openFileFromFinder = useCallback(
    (rel: string) => {
      if (!fileSessionId) return;
      void openEditorTab(rel, undefined, { session: fileSessionId }).catch((e) =>
        toastError(t("editorOpenError"), e),
      );
    },
    [fileSessionId, t],
  );

  /**
   * O core terminou de carregar?
   *
   * `false` não é "vazio", é "ainda não sei". O boot do core roda numa thread
   * e um comando que chega antes dela terminar devolve listas vazias — tratar
   * isso como estado final desenha "nenhuma sessão" por cima das que estão
   * voltando.
   */
  const [bootReady, setBootReady] = useState(false);
  // Espelho de `bootReady` para quem lê de dentro de um `await`: a closure de
  // uma resposta que demorou guarda o valor de quando a chamada saiu, e o boot
  // pode ter terminado no meio do caminho.
  const bootReadyRef = useRef(false);
  const markReady = useCallback(() => {
    bootReadyRef.current = true;
    setBootReady(true);
  }, []);

  /**
   * Porta única das respostas do core que carregam `ready`.
   *
   * Devolve o dado quando ele vale como estado, e `null` quando a resposta é do
   * meio do boot — aí quem aplicaria estaria apagando o que está voltando. As
   * duas invariantes (o `ready` não regride; a lista só se aplica quando
   * `ready`) vivem em `mergeLoaded`, e não em cada chamador.
   */
  const acceptLoaded = useCallback(
    <T,>(response: Loaded<T> | null | undefined): T | null => {
      const update = mergeLoaded(bootReadyRef.current, response);
      if (update.ready) markReady();
      return update.value;
    },
    [markReady],
  );

  // O splash espera por isto. Ver `main.tsx`.
  useEffect(() => {
    if (bootReady) window.dispatchEvent(new Event(SPLASH_DONE_EVENT));
  }, [bootReady]);

  // Todos os panes da aba, e o que a tela mostra: com um maximizado (quadro
  // PanesZoomTroca Z2), só ele.
  const fullPaneLayout = useMemo(
    () => (activeTab?.root ? computeRects(activeTab.root) : null),
    [activeTab],
  );
  const paneLayout = useMemo(
    () => fullPaneLayout && zoomedLayout(fullPaneLayout, activeTab?.zoomed),
    [fullPaneLayout, activeTab],
  );

  /**
   * As sessões que ocupam um painel em ALGUMA aba, de qualquer workspace.
   *
   * Só elas ganham um `xterm.js`. Sem este corte, o `sessions.map` do render
   * montava um terminal por sessão da LISTA — e a lista guarda sessão morta: no
   * modo `Resume`, que é o padrão, agente e container encerrados nunca são
   * esquecidos. Medido num banco real: 22 sessões, todas `exited`, zero painéis
   * — 22 instâncias de xterm construídas no boot, nenhuma visível, cada uma com
   * seu `attach_session`, seus listeners e seu `ResizeObserver`. E como a
   * tabela só cresce, o app ficava mais lento a cada uso.
   *
   * > [!warning] Em QUALQUER aba, não na ativa. `paneLayout` acima só conhece a
   * > aba ativa; filtrar por ele desmontaria os terminais das outras abas a
   * > cada troca, e o xterm remontado volta com a tela que o core reenvia, não
   * > com o scrollback que o webview tinha. Trocaria um problema por outro.
   */
  const pannedSessions = useMemo(() => {
    const ids = new Set<string>();
    for (const workspace of layout.workspaces) {
      for (const tab of workspace.tabs) {
        if (!tab.root) continue;
        for (const pane of computeRects(tab.root).panes) ids.add(pane.session);
      }
    }
    return ids;
  }, [layout.workspaces]);

  /** Recarrega a lista de sessões. Devolve se o core respondeu pronto. */
  const refreshSessions = useCallback(async () => {
    const all = await listSessions().catch(() => null);
    const loaded = acceptLoaded(all);
    if (loaded) setSessions(loaded);
    return loaded !== null;
  }, [acceptLoaded]);

  /** O layout também veio vazio do meio do boot; reconsultar é a outra metade. */
  const refreshLayout = useCallback(() => {
    void layoutState()
      .then((next) => {
        const loaded = acceptLoaded(next);
        if (!loaded) return;
        setLayout(loaded);
        promptNewSessionIfEmpty(true, loaded.workspaces.length);
      })
      .catch(() => {});
  }, [acceptLoaded, promptNewSessionIfEmpty]);

  /**
   * As 16 preferências, aplicadas de uma vez — e recuperáveis.
   *
   * Antes cada uma era um `getPref` com `.catch` próprio, então uma falha
   * custava UMA configuração. Trocar por uma chamada só tirou 18 travessias da
   * main thread do caminho crítico, mas transformou a falha em tudo-ou-nada: se
   * o `boot_snapshot` rejeitar — e ele rejeita quando o `store.prefs()` falha,
   * por exemplo com `SQLITE_BUSY` depois do `busy_timeout` enquanto a thread de
   * boot martela o mesmo mutex —, TODA preferência cai no padrão pela vida da
   * janela: fonte, toolbar, atalhos, modo prompt, editor.
   *
   * O `ref` é o que permite recuperar sem estragar: o poll já volta a perguntar
   * enquanto o boot não terminou, então ele reaplica se a primeira tentativa não
   * trouxe nada — e uma vez aplicadas, uma resposta atrasada não pisa por cima
   * do que o dono mudou nas Configurações nesse meio-tempo.
   */
  const prefsApplied = useRef(false);
  const applyPrefsRef = useRef<(p: Record<string, string>) => void>(() => {});
  /**
   * Repesca as preferências quando a primeira tentativa não as trouxe.
   *
   * Mora aqui, e não dentro de um dos caminhos, porque **os dois** chegam ao
   * pronto e nenhum é garantido: o `app://ready` costuma ganhar do primeiro
   * tick do poll — o boot normal termina em ~80ms —, e o poll é a única via
   * quando o evento se perde na janela do `listen()`. Instalada num caminho só,
   * a rede fica inalcançável justamente no caso comum.
   */
  const recoverPrefs = useCallback(() => {
    if (prefsApplied.current) return;
    void bootSnapshot()
      .then((full) => applyPrefsRef.current(full.prefs))
      .catch(() => {});
  }, []);
  const applyPrefs = useCallback((prefs: Record<string, string>) => {
    if (prefsApplied.current) return;
    prefsApplied.current = true;
    const pref = (key: string) => prefs[key] ?? null;
    const detailsRaw = pref(DETAILS_PREF_KEY);
    const overridesRaw = pref(DETAILS_OVERRIDES_KEY);
    const nameRaw = pref(ACCOUNT_NAME_KEY);
    const bindingsRaw = pref(BINDINGS_PREF_KEY);
    const fontRaw = pref(FONT_SIZE_KEY);
    const containersRaw = pref(SHOW_CONTAINERS_KEY);
    const gitStatusRaw = pref(GIT_STATUS_KEY);
    const shellIntegrationRaw = pref(SHELL_INTEGRATION_KEY);
    const startupRaw = pref(STARTUP_KEY);
    const toolbarRaw = pref(TOOLBAR_PREF_KEY);
    const richInputRaw = pref(RICH_INPUT_PREF_KEY);
    const editorRaw = pref(EDITOR_PREF_KEY);
    const worktreeDefaultRaw = pref(WORKTREE_DEFAULT_KEY);
    const focusHudRaw = pref(FOCUS_HUD_KEY);
    const reviewAgentRaw = pref(REVIEW_AGENT_KEY);
    const promptModeRaw = pref(PROMPT_MODE_PREF_KEY);
    setSidebarWidth(parseSidebarWidth(pref(SIDEBAR_WIDTH_KEY)));
    setAgentsWidth(parseAgentsSideWidth(pref(AGENTS_SIDE_WIDTH_KEY)));
    setAgentsHeight(parseAgentsBelowHeight(pref(AGENTS_BELOW_HEIGHT_KEY)));
    setPromptModePref(promptModeEnabled(promptModeRaw));
    if (detailsRaw === "on" || detailsRaw === "off") setDetailsPref(detailsRaw);
    if (overridesRaw) {
      try {
        setDetailOverrides(
          JSON.parse(overridesRaw) as Record<string, DetailsPref>,
        );
      } catch {
        setDetailOverrides({});
      }
    }
    if (nameRaw) setAccountName(nameRaw);
    setBindings(parseBindings(bindingsRaw));
    setShowContainers(containersRaw === "on");
    setShowGitStatus(gitStatusRaw !== "off");
    setShellIntegration(shellIntegrationRaw !== "off");
    setStartup(parseStartupMode(startupRaw));
    setToolbarPref(parseToolbarPref(toolbarRaw));
    if (editorRaw) setEditorPref(editorRaw);
    setWorktreeDefault(worktreeDefaultRaw === "on");
    setFocusHud(focusHudRaw === "on");
    if (reviewAgentRaw) setReviewAgent(reviewAgentRaw);
    const richInput = parseRichInputPref(richInputRaw);
    setRichInputPref(richInput);
    if (richInput.agentRegex) {
      void setAgentMatchPattern(richInput.agentRegex)
        .then((accepted) => setRichInputRegexInvalid(!accepted))
        .catch(() => setRichInputRegexInvalid(true));
    }
    const fontSize = Number(fontRaw);
    if (fontSize >= 10 && fontSize <= 20) setDefaultFontSize(fontSize);
    setDefaultLineHeight(parseLineHeightPref(pref(LINE_HEIGHT_KEY)) ?? 1);
  }, []);
  applyPrefsRef.current = applyPrefs;

  // A thread de boot morreu, e o vazio na tela é falha e não ausência de dado.
  //
  // O core abre o portão mesmo em pânico — senão todo comando de escrita
  // pagaria o timeout de espera e a falha viraria lentidão —, e logo em seguida
  // manda o `app://ready`. Sem consumir ESTE evento, um boot que morreu fica
  // indistinguível de um app que simplesmente não tem sessão, e o usuário
  // conclui que perdeu o trabalho em vez de que algo quebrou.
  //
  // O aviso é o mesmo para as duas vias — o evento, que é o caminho rápido, e o
  // campo `bootFailure` do snapshot, que é a rede quando o evento se perde. Um
  // `ref` guarda o que já foi avisado: as duas podem chegar, e avisar duas
  // vezes da mesma falha é ruído.
  const bootFailureSeen = useRef(false);
  const reportBootFailure = useCallback(
    (failure: BootFailure) => {
      if (bootFailureSeen.current) return;
      bootFailureSeen.current = true;
      // O título vem do `kind`, não da mensagem — ver `bootFailureTitleKey`,
      // que é onde mora o porquê e o que quebra se aparecer origem nova.
      toastError(t(bootFailureTitleKey(failure.kind)), failure.message);
    },
    [t],
  );
  useEffect(() => {
    const unlisten = onBootFailed(reportBootFailure);
    return () => {
      void unlisten.then((off) => off());
    };
  }, [reportBootFailure]);

  // `~/.tyba/config.toml`: o core valida, aplica e manda. Aqui só se pinta.
  // Os avisos do arranque saem antes de o listener existir, então o mount
  // pede a lista vigente; os seguintes chegam pelo evento.
  useEffect(() => {
    const warn = (warnings: string[]) => {
      if (warnings.length === 0) return;
      pushToast({
        tone: "warning",
        title: t("configWarningTitle"),
        detail: warnings.join("\n"),
      });
    };
    void configWarnings().then(warn).catch(() => {});
    // Modo diagnóstico ligado de uma execução anterior: os erros de IPC
    // passam a ir ao log desde já.
    void diagnosticModeGet().catch(() => {});
    const offWarnings = onConfigWarnings(warn);
    const offLayoutNotice = onLayoutNotice((message) =>
      pushToast({ tone: "warning", title: t("layoutNoticeTitle"), detail: message }),
    );
    const offPrefs = onConfigPrefs((prefs) => {
      setBindings(parseBindings(prefs[BINDINGS_PREF_KEY] ?? null));
      const size = Number(prefs[FONT_SIZE_KEY] ?? 13);
      if (size >= 10 && size <= 20) setDefaultFontSize(size);
      setDefaultLineHeight(parseLineHeightPref(prefs[LINE_HEIGHT_KEY]) ?? 1);
    });
    return () => {
      void offWarnings.then((off) => off());
      void offLayoutNotice.then((off) => off());
      void offPrefs.then((off) => off());
    };
  }, [t]);

  // Entrega B (§5.3): o toast é a superfície PRIMÁRIA do 1-clique — com
  // $BROWSER setado, o fallback na tela do próprio Claude só aparece depois
  // de 3s (M8). O clique é a única coisa que abre o navegador (item 26 do
  // contrato) — nunca acontece sozinho.
  useEffect(() => {
    const unlisten = onAgentOpenUrl((payload) => {
      pushToast(agentOpenUrlToastInput(payload, t));
    });
    return () => {
      void unlisten.then((off) => off());
    };
  }, [t]);

  // Resultado do `.tyba/setup.sh` que o core roda depois de criar o worktree.
  useEffect(() => {
    const unlisten = onWorktreeSetup((result) => {
      pushToast(worktreeSetupToastInput(result, t));
    });
    return () => {
      void unlisten.then((off) => off());
    };
  }, [t]);

  // Aviso sem ação (ao contrário do toast acima) -- cada SandboxWarningKind
  // vira um toast warning com o texto do §6 (item 35 do contrato).
  //
  // Review r1 (v0.6.2), MAJOR: pro `FilhoDesconhecidoEmClaude` (alarme de
  // deriva), `onDismiss` manda o ack pro core (`ackDriftWarning`) SÓ quando
  // este toast é de fato dispensado -- nunca na mera chegada do evento. É o
  // que garante que o dedupe durável (`drift.warned_unclassified_children`
  // no core) só marca "visto" depois que o dono realmente viu: se o evento
  // se perder antes de virar toast (sem listener no instante do emit), o
  // `onDismiss` nunca roda, o ack nunca acontece, e o core volta a oferecer
  // o mesmo nome no próximo spawn de sessão.
  //
  // Review de segurança r2 (v0.6.2), MAJOR: e SE o toast chegar a aparecer,
  // não pode sumir sozinho -- nenhum `SandboxWarningKind` tem `action`, e
  // sem `sticky` o auto-dismiss de ~9s (`toastDuration`) dispararia o
  // `onDismiss` (e o ack durável) sem o dono ter visto nada. A montagem
  // inteira do `ToastInput` (sticky + onDismiss condicional) mora em
  // `sandboxWarningToastInput` -- testável sem i18n/IPC reais.
  useEffect(() => {
    const unlisten = onAgentSandboxWarning((payload) => {
      const title = t(sandboxWarningTitleKey(payload.kind), {
        detail: payload.detail ?? "",
      });
      pushToast(
        sandboxWarningToastInput(payload, title, (names) => {
          void ackDriftWarning(names).catch(() => {});
        }),
      );
    });
    return () => {
      void unlisten.then((off) => off());
    };
  }, [t]);

  // Entrega C: `agent://auth-alert` roteia por `phase` (F1/F2 do contrato de
  // cobertura). Preflight roda ANTES de o agente falar -- a sessão ainda nem
  // tem prompt na tela, então vira toast (sticky, sem ação: a URL de login
  // da Entrega B chega depois, por `agent://open-url`, e não é este evento).
  // Runtime é a faixa por sessão (F2/F8) -- o `useEffect` seguinte, que já
  // observa `sessions`, cuida do "some" por recovery.
  useEffect(() => {
    const unlisten = onAgentAuthAlert((payload) => {
      if (payload.phase === "preflight") {
        pushToast(
          authAlertToastInput(
            t(authAlertMessageKey(payload.kind, payload.phase)),
          ),
        );
        return;
      }
      setRuntimeAuthAlerts((prev) =>
        withRuntimeAuthAlert(prev, payload.session_id, payload.kind),
      );
    });
    return () => {
      void unlisten.then((off) => off());
    };
  }, [t]);

  // `agent://alert` (proposta 4 da ia-v2): falha de turno e limite de uso
  // viram toast. O aviso do sistema, fora de foco e conforme a preferência,
  // o core já mandou — aqui é só a superfície dentro do app. O título da
  // sessão vem de um ref para o listener não ser refeito a cada update.
  const alertSessionsRef = useRef(sessions);
  alertSessionsRef.current = sessions;
  useEffect(() => {
    const unlisten = onAgentAlert((payload) => {
      const title =
        alertSessionsRef.current.find((s) => s.id === payload.session_id)?.title ?? null;
      pushToast(agentAlertToast(payload, title, i18n.language, t));
    });
    return () => {
      void unlisten.then((off) => off());
    };
  }, [t, i18n.language]);

  // F3: metade "recovery" do dismiss -- a mesma sessão que carrega a faixa
  // volta a `running` (o dono rodou `/login` e o agente seguiu). `sessions`
  // já chega atualizado por `onSessionStatus` (ver o efeito que popula esse
  // state), então este efeito só precisa reagir à mudança, nunca escutar
  // IPC por conta própria.
  useEffect(() => {
    if (runtimeAuthAlerts.size === 0) return;
    setRuntimeAuthAlerts((prev) => withoutRecoveredAuthAlerts(prev, sessions));
  }, [sessions, runtimeAuthAlerts.size]);

  // O core avisa quando a thread de boot termina. Só então o que veio vazio
  // vira estado — antes disso é transitório.
  //
  // > [!warning] O aviso pode não chegar. `listen()` do Tauri é assíncrono:
  // > entre pedir o registro e o listener existir de fato há uma janela, e o
  // > `app://ready` emitido dentro dela se perde — o core não reenvia. Por isso
  // > o poll ao lado do listener: ele não depende da entrega de nada. Os dois
  // > caminhos param juntos, porque marcar `bootReady` muda a dependência e
  // > desmonta este efeito; e se rodarem em paralelo por um instante, nenhum
  // > desfaz o outro — `mergeLoaded` não deixa o `ready` regredir nem aplica
  // > lista de resposta que não veio pronta.
  useEffect(() => {
    if (bootReady) return;
    let stopped = false;
    let timer: number | undefined;
    const startedAt = Date.now();

    const unlisten = onAppReady(() => {
      markReady();
      void refreshSessions();
      refreshLayout();
      // O evento normalmente ganha do primeiro tick, e `markReady` desmonta
      // este efeito — então a repesca tem de sair daqui também, senão ela só
      // funciona no caso raro em que o evento se perde.
      recoverPrefs();
    });

    const tick = async () => {
      // `boot_snapshot` e não `list_sessions`: os dois são `async` no core,
      // então nenhum roda na main thread do macOS — a que desenha o webview —,
      // mas só este traz o `bootFailure`. E o evento que carregaria essa
      // notícia sofre a mesma corrida de entrega que o `app://ready`, com o
      // agravante de a thread de boot começar dentro do `.setup()`, antes de o
      // webview existir. Sem o campo aqui, um pânico cedo não chegaria nunca.
      //
      // De quebra, uma pergunta em vez de duas: sessões e layout vêm juntos.
      // `boot_gate` e não `boot_snapshot`: os dois são `async` no core, mas o
      // snapshot completo roda `store.prefs()` a cada chamada, tomando o mesmo
      // mutex que a thread de boot usa. O poll estava disputando o lock com a
      // coisa que ele espera terminar — e descartando o resultado, porque o
      // `mergeLoaded` recusa payload que não veio pronto.
      const gate = await bootGate().catch(() => null);
      if (gate?.bootFailure) reportBootFailure(gate.bootFailure);
      const loaded = acceptLoaded(
        gate?.loaded ? { ready: gate.ready, value: gate.loaded } : null,
      );
      if (loaded) {
        setSessions(loaded.sessions);
        setLayout(loaded.layout);
        promptNewSessionIfEmpty(true, loaded.layout.workspaces.length);
        // As prefs não vêm no portão, e o mount pode não tê-las trazido — a
        // chamada dele rejeita inteira quando o `store.prefs()` falha.
        recoverPrefs();
      }
      // O `stopped` só é consultado no fim, de propósito: o próprio sucesso
      // deste tick sobe o `bootReady` e desmonta o efeito, e desistir por causa
      // disso deixaria layout e falha sem aplicar.
      schedule(loaded !== null);
    };
    const schedule = (ready: boolean) => {
      const delay = nextBootPoll({ ready, elapsedMs: Date.now() - startedAt });
      if (delay === null || stopped) return;
      timer = window.setTimeout(() => void tick(), delay);
    };
    schedule(false);

    return () => {
      stopped = true;
      window.clearTimeout(timer);
      void unlisten.then((off) => off());
    };
  }, [bootReady, markReady, refreshSessions, refreshLayout, recoverPrefs]);

  const sessionById = useMemo(
    () => new Map(sessions.map((s) => [s.id, s])),
    [sessions],
  );
  // As sessões deste app: a lista do daemon de um Host não oferece abrir de
  // novo a que já está aqui (R2, quadros 3 e 4).
  // A desanexada fica, morta e sem aba (o histórico): só ela o "Abrir" religa.
  const hereSessionIds = useMemo<ReadonlySet<string>>(() => {
    const bound = new Set(
      layout.workspaces.flatMap((w) =>
        w.tabs.flatMap((tab) => (tab.root ? leafSessions(tab.root) : [])),
      ),
    );
    return remoteHereSessionIds(sessions, bound);
  }, [sessions, layout.workspaces]);

  const [collapsedGroups, setCollapsedGroups] = useState<
    Record<string, boolean>
  >({});
  const [sshHosts, setSshHosts] = useState<Host[]>([]);
  const [hostGroups, setHostGroups] = useState<HostGroup[]>([]);
  // A cor de cada Host, para o glifo da aba de sessão no daemon dele (R2).
  const hostColors = useMemo(
    () => Object.fromEntries(sshHosts.map((h) => [h.id, h.color])),
    [sshHosts],
  );
  const [hostPickerOpen, setHostPickerOpen] = useState(false);
  // Uma falha de conexão pode vir de Host criado depois da última leitura;
  // o cartão precisa dele para o "Editar host" e o `ssh-keygen -R`.
  const failedSshSessions = useMemo(
    () =>
      sessions
        .filter((s) => s.kind.type === "ssh" && s.connection === "failed")
        .map((s) => s.id)
        .sort()
        .join("\n"),
    [sessions],
  );
  const reloadHosts = useCallback(() => {
    void listHosts()
      .then(setSshHosts)
      .catch(() => {});
    void listHostGroups()
      .then(setHostGroups)
      .catch(() => {});
  }, []);
  useEffect(() => {
    reloadHosts();
  }, [reloadHosts, hostPickerOpen, failedSshSessions]);
  // A tela de conexões grava por conta própria; sem o evento, a cópia daqui
  // (subtítulo `user@host` da barra lateral) fica com o valor antigo.
  useEffect(() => {
    const unlisten = onHostsChanged(reloadHosts);
    return () => {
      void unlisten.then((off) => off());
    };
  }, [reloadHosts]);
  const [hostEditor, setHostEditor] = useState<HostDialogState>(null);
  const editSshHost = useCallback(
    (hostId: string) => {
      const known = sshHosts.find((h) => h.id === hostId);
      if (known) {
        setHostEditor({ mode: "edit", host: known });
        return;
      }
      void listHosts()
        .then((hosts) => {
          setSshHosts(hosts);
          const host = hosts.find((h) => h.id === hostId);
          if (host) setHostEditor({ mode: "edit", host });
        })
        .catch((e) =>
          toastError(t("connectionsActionFailed"), translateError(e, t)),
        );
    },
    [sshHosts, t],
  );
  const knownHostsCommandFor = useCallback(
    (hostId: string): string | null => {
      const host = sshHosts.find((h) => h.id === hostId);
      return host ? knownHostsRemoveCommand(host.hostname, host.port) : null;
    },
    [sshHosts],
  );

  const sideView = activeWorkspace?.side_view ?? null;
  const sideTarget = useMemo(
    () =>
      sideView?.startsWith("diff:")
        ? (sessionById.get(sideView.slice(5)) ?? null)
        : null,
    [sideView, sessionById],
  );
  const servicesTarget = useMemo(() => {
    const view = parseSideView(sideView);
    return view?.kind === "services" ? (sessionById.get(view.session) ?? null) : null;
  }, [sideView, sessionById]);
  const filesTarget = useMemo(
    () =>
      sideView?.startsWith("files:")
        ? (sessionById.get(sideView.slice(6)) ?? null)
        : null,
    [sideView, sessionById],
  );
  const gitPanelTarget = useMemo(() => {
    const view = parseSideView(sideView);
    return view?.kind === "git" && view.session
      ? (sessionById.get(view.session) ?? null)
      : null;
  }, [sideView, sessionById]);
  const dockerPanelTarget = useMemo(() => {
    const view = parseSideView(sideView);
    return view?.kind === "docker" && view.session
      ? (sessionById.get(view.session) ?? null)
      : null;
  }, [sideView, sessionById]);
  const historyPanelTarget = useMemo(() => {
    const view = parseSideView(sideView);
    return view?.kind === "history" && view.session
      ? (sessionById.get(view.session) ?? null)
      : null;
  }, [sideView, sessionById]);
  // Docker numa sessão SSH fala com o servidor dela (alias no ssh_config).
  const dockerPanelHost = useMemo(() => {
    const kind = dockerPanelTarget?.kind;
    if (kind?.type !== "ssh") return null;
    return sshHosts.find((h) => h.id === kind.host_id)?.alias ?? null;
  }, [dockerPanelTarget, sshHosts]);
  // Serviços numa sessão SSH listam as portas do servidor dela.
  const servicesHostAlias = useMemo(() => {
    const kind = servicesTarget?.kind;
    if (kind?.type !== "ssh") return null;
    return sshHosts.find((h) => h.id === kind.host_id)?.alias ?? null;
  }, [servicesTarget, sshHosts]);
  const sideExpanded = Boolean(sideView && activeWorkspace?.side_expanded);
  const sideRatio = activeWorkspace?.side_ratio ?? 0.5;

  const reducedMotion = useMemo(
    () => window.matchMedia("(prefers-reduced-motion: reduce)").matches,
    [],
  );
  // Tela cheia de Git: `git:<id>` no slot vira a tela por cima da área
  // principal, não um painel de 380px. Fica montada durante a saída.
  const gitMotion = usePresence(gitPanelTarget !== null, reducedMotion ? 0 : 260);
  const lastGitSessionRef = useRef<Session | null>(null);
  if (gitPanelTarget) lastGitSessionRef.current = gitPanelTarget;
  const gitScreenSession = gitPanelTarget ?? (gitMotion.mounted ? lastGitSessionRef.current : null);
  // Tela cheia de Arquivos: mesma entrada/saída da de Git.
  const filesMotion = usePresence(filesTarget !== null, reducedMotion ? 0 : 260);
  const lastFilesSessionRef = useRef<Session | null>(null);
  if (filesTarget) lastFilesSessionRef.current = filesTarget;
  const filesScreenSession =
    filesTarget ?? (filesMotion.mounted ? lastFilesSessionRef.current : null);
  // Launch config e Configurações entram e saem como as outras telas cheias.
  const launchMotion = usePresence(launchDraft !== null, reducedMotion ? 0 : 260);
  const lastLaunchDraftRef = useRef<LaunchConfigDraftState | null>(null);
  if (launchDraft) lastLaunchDraftRef.current = launchDraft;
  const shownLaunchDraft = launchDraft ?? (launchMotion.mounted ? lastLaunchDraftRef.current : null);
  const [settingsExiting, setSettingsExiting] = useState(false);
  const dockerMotion = usePresence(dockerPanelTarget !== null, reducedMotion ? 0 : 260);
  const lastDockerSessionRef = useRef<Session | null>(null);
  if (dockerPanelTarget) lastDockerSessionRef.current = dockerPanelTarget;
  const dockerScreenSession =
    dockerPanelTarget ?? (dockerMotion.mounted ? lastDockerSessionRef.current : null);
  const servicesMotion = usePresence(servicesTarget !== null, reducedMotion ? 0 : 260);
  const lastServicesSessionRef = useRef<Session | null>(null);
  if (servicesTarget) lastServicesSessionRef.current = servicesTarget;
  const servicesScreenSession =
    servicesTarget ?? (servicesMotion.mounted ? lastServicesSessionRef.current : null);
  // Tela cheia por cima do terminal: a gaveta Fila/Agentes é do terminal e
  // some enquanto ela está aberta (sobrava por cima do Docker e dos PRs).
  const screenOverTerminal = Boolean(
    gitScreenSession || filesScreenSession || dockerScreenSession || servicesScreenSession,
  );
  const agentsSideActive = Boolean(sideView?.startsWith("agents:"));
  const agentsMotion = usePresence(agentsSideActive, reducedMotion ? 0 : 150);
  const lastAgentsSessionRef = useRef<SessionId | null>(null);
  useEffect(() => {
    if (sideView?.startsWith("agents:")) {
      lastAgentsSessionRef.current = sideView.slice(7);
    }
  }, [sideView]);

  // O painel Agentes continua montado durante o fade de saída (agentsMotion):
  // renderSideView guarda a sessão que estava aberta para desenhar o último
  // quadro enquanto ela sai, sem que a coluna principal reflua na hora.
  // A superfície de agentes é uma coluna estreita de largura fixa (A5.3): o
  // terminal fica com o resto. Expandida, ocupa tudo como as outras views.
  const { sideVisible, renderSideView, agentsSideNarrow, slot: mainSlot } =
    mainColumn(
      // Git, Arquivos e Docker são telas cheias por cima, não coluna lateral.
      sideSlotView(sideView),
      agentsMotion.mounted,
      lastAgentsSessionRef.current,
      sideExpanded,
      sideRatio,
    );
  // Aba dividida: o painel de agentes desce para baixo dos panes, na
  // horizontal, em vez de espremer os dois de lado.
  const agentsBelow =
    agentsSideNarrow &&
    Boolean(renderSideView?.startsWith("agents:")) &&
    fullPaneLayout != null &&
    paneCount(fullPaneLayout) >= 2 &&
    !activeTab?.zoomed;
  const agentsTarget = useMemo(() => {
    const sid = renderSideView?.startsWith("agents:")
      ? renderSideView.slice(7)
      : null;
    return sid ? (sessionById.get(sid) ?? null) : null;
  }, [renderSideView, sessionById]);

  // Sessão dona do painel Agentes morreu (exited/failed) ou sumiu → nada vivo
  // pra ver, fecha o side view.
  const closingAgentsPanels = useRef<Set<string>>(new Set());
  const seenAgentSessions = useRef<Set<string>>(new Set());
  useEffect(() => {
    for (const s of sessions) seenAgentSessions.current.add(s.id);
    const dead = new Set(
      deadAgentsPanels(layout.workspaces, sessions, seenAgentSessions.current),
    );
    for (const id of [...closingAgentsPanels.current]) {
      if (!dead.has(id)) closingAgentsPanels.current.delete(id);
    }
    for (const wsId of dead) {
      if (closingAgentsPanels.current.has(wsId)) continue;
      closingAgentsPanels.current.add(wsId);
      void closeSideView(wsId).catch(() =>
        closingAgentsPanels.current.delete(wsId),
      );
    }
  }, [layout.workspaces, sessions]);

  // `mainSlot`, não só `sideView`: o painel Agentes fecha com fade e só libera
  // a largura quando desmonta — ver `mainColumn`. O ResizeObserver do terminal
  // sozinho não bastou para pegar essa volta à largura cheia.
  useEffect(() => {
    requestTerminalRelayout();
  }, [sideView, sideRatio, sideExpanded, mainSlot, agentsBelow]);

  const mainAreaRef = useRef<HTMLDivElement>(null);
  const sideDragThrottle = useRef(0);
  const startSideDrag = useCallback(
    (e: React.PointerEvent) => {
      const wsId: string = activeWorkspace?.id ?? "";
      if (!wsId) return;
      e.preventDefault();
      const bounds = mainAreaRef.current?.getBoundingClientRect();
      if (!bounds || bounds.width === 0) return;
      // O limite tem que ser em PIXEL, não em fração. Com 10%/90% um painel
      // numa janela de 1512px podia ir a ~151px — e a coluna da árvore é
      // `w-[240px] shrink-0`, que não encolhe: o painel ficava menor que o
      // próprio conteúdo e a árvore transbordava por baixo do terminal.
      // A fração só existe porque é o que o core persiste; o clamp acontece
      // antes da conversão.
      const compute = (ev: PointerEvent) => {
        const min = Math.min(SIDE_MIN_PX, bounds.width / 2);
        const max = Math.max(min, bounds.width - MAIN_MIN_PX);
        const px = Math.min(max, Math.max(min, bounds.right - ev.clientX));
        return px / bounds.width;
      };
      const up = (ev: PointerEvent) => {
        window.removeEventListener("pointermove", move);
        window.removeEventListener("pointerup", up);
        void setSideViewRatio(wsId, compute(ev), true).catch(() => {});
      };
      function move(ev: PointerEvent) {
        if (ev.buttons === 0) {
          up(ev);
          return;
        }
        const now = Date.now();
        if (now - sideDragThrottle.current < 80) return;
        sideDragThrottle.current = now;
        void setSideViewRatio(wsId, compute(ev), false).catch(() => {});
      }
      window.addEventListener("pointermove", move);
      window.addEventListener("pointerup", up);
    },
    [activeWorkspace],
  );

  // No split, a altura do painel de agentes, arrastada pela borda de cima.
  const startAgentsBelowDrag = useCallback((e: React.PointerEvent) => {
    e.preventDefault();
    const bounds = mainAreaRef.current?.getBoundingClientRect();
    if (!bounds || bounds.height === 0) return;
    const heightAt = (ev: PointerEvent) =>
      agentsBelowHeight(bounds.bottom - ev.clientY, bounds.height, MAIN_MIN_HEIGHT_PX);
    const up = (ev: PointerEvent) => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      setAgentsHeight(heightAt(ev));
      requestTerminalRelayout();
      void setPref(AGENTS_BELOW_HEIGHT_KEY, String(heightAt(ev))).catch(() => {});
    };
    function move(ev: PointerEvent) {
      if (ev.buttons === 0) {
        up(ev);
        return;
      }
      setAgentsHeight(heightAt(ev));
    }
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  }, []);

  // Largura do painel de agentes, arrastada pela borda esquerda dele. Como a
  // barra lateral: relayout do terminal e gravação da pref só no fim.
  const startAgentsSideDrag = useCallback((e: React.PointerEvent) => {
    e.preventDefault();
    const bounds = mainAreaRef.current?.getBoundingClientRect();
    if (!bounds || bounds.width === 0) return;
    const widthAt = (ev: PointerEvent) =>
      agentsSideWidth(bounds.right - ev.clientX, bounds.width, MAIN_MIN_PX);
    const up = (ev: PointerEvent) => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      setAgentsWidth(widthAt(ev));
      requestTerminalRelayout();
      void setPref(AGENTS_SIDE_WIDTH_KEY, String(widthAt(ev))).catch(() => {});
    };
    function move(ev: PointerEvent) {
      if (ev.buttons === 0) {
        up(ev);
        return;
      }
      setAgentsWidth(widthAt(ev));
    }
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  }, []);

  const sessionIdsRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    sessionIdsRef.current = new Set(sessions.map((s) => s.id));
  }, [sessions]);
  const layoutRef = useRef<LayoutState>(layout);
  useEffect(() => {
    layoutRef.current = layout;
  }, [layout]);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;
    void onSubagentsChanged((p) => {
      if (cancelled) return;
      setSubagentsBySession((prev) => {
        const next = new Map(prev);
        next.set(p.session_id, {
          focused: p.focused,
          following: p.following,
          subagents: p.subagents,
        });
        return next;
      });
    }).then((un) => {
      if (cancelled) un();
      else unlisten = un;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;
    const put = (d: DrawerState) =>
      setDrawers((prev) => new Map(prev).set(d.session_id, d));
    void onAgentsDrawerChanged((d) => {
      if (!cancelled) put(d);
    }).then((un) => {
      if (cancelled) un();
      else unlisten = un;
    });
    void agentsDrawerList()
      .then((list) => {
        if (cancelled) return;
        setDrawers((prev) => {
          const next = new Map(prev);
          for (const d of list) if (!next.has(d.session_id)) next.set(d.session_id, d);
          return next;
        });
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    const live = new Set(sessions.map((s) => s.id));
    setSubagentsBySession((prev) => {
      let changed = false;
      const next = new Map(prev);
      for (const key of [...next.keys()]) {
        if (!live.has(key)) {
          next.delete(key);
          changed = true;
        }
      }
      return changed ? next : prev;
    });
    for (const s of sessions) {
      if (s.kind.type !== "agent") continue;
      void listSubagents(s.id)
        .then((snap) => {
          if (snap.subagents.length === 0) return;
          setSubagentsBySession((prev) =>
            prev.has(s.id) ? prev : new Map(prev).set(s.id, snap),
          );
        })
        .catch(() => {});
    }
  }, [sessions]);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;
    void onAgentDetected((p) => {
      if (cancelled) return;
      setDetectedBySession((prev) => {
        const state = withHostingState(p);
        if (state) return new Map(prev).set(p.session_id, state);
        if (!prev.has(p.session_id)) return prev;
        const next = new Map(prev);
        next.delete(p.session_id);
        return next;
      });
    }).then((un) => {
      if (cancelled) un();
      else unlisten = un;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  const typedAgentSessions = useMemo(
    () => new Set(detectedBySession.keys()),
    [detectedBySession],
  );
  // O agente que a sonda de processo achou em cada sessão, pelo nome curto: é
  // o que põe o `codex` digitado (sem palpite de tela) nos cartões de Agentes
  // e no ícone da linha da sessão.
  const detectedAgents = useMemo(
    () =>
      new Map(
        [...detectedBySession].map(([id, d]) => [
          id,
          runnerLabel({ type: "agent", runner: d.kind }) ?? "",
        ]),
      ),
    [detectedBySession],
  );

  const probedDetection = useRef<Set<string>>(new Set());
  useEffect(() => {
    const live = new Set(sessions.map((s) => s.id));
    setDetectedBySession((prev) => {
      let changed = false;
      const next = new Map(prev);
      for (const key of [...next.keys()]) {
        if (!live.has(key)) {
          next.delete(key);
          changed = true;
        }
      }
      return changed ? next : prev;
    });
    for (const id of [...probedDetection.current]) {
      if (!live.has(id)) probedDetection.current.delete(id);
    }
    for (const s of sessions) {
      if (s.kind.type !== "shell" || probedDetection.current.has(s.id)) continue;
      probedDetection.current.add(s.id);
      void detectedAgent(s.id)
        .then((p) => {
          const state = p ? withHostingState(p) : null;
          if (!state) return;
          setDetectedBySession((prev) =>
            prev.has(s.id) ? prev : new Map(prev).set(s.id, state),
          );
        })
        .catch(() => probedDetection.current.delete(s.id));
    }
  }, [sessions]);

  // Shim v2, Track C (tech-spec §9): toast único, na primeira transição
  // hosting=false -> true que o app vê. Não é gatilho de abertura de sessão
  // (não colide com a ADR 2026-08-22) — dispara de `detectedBySession`, que
  // só muda quando o poll do core detecta ou perde um agente.
  useEffect(() => {
    const anyHosting = [...detectedBySession.values()].some((d) => d.hosting);
    const alreadySeen =
      localStorage.getItem(HOSTING_INTRO_TOAST_SEEN_KEY) === "1";
    if (!shouldShowHostingIntroToast(alreadySeen, anyHosting)) return;
    localStorage.setItem(HOSTING_INTRO_TOAST_SEEN_KEY, "1");
    pushToast(hostingIntroToastInput(t));
  }, [detectedBySession, t]);

  const worktreeRepoRoots = useMemo(() => {
    const roots = new Set<string>();
    for (const w of layout.workspaces) {
      if (w.repo_root) roots.add(w.repo_root);
    }
    return [...roots];
  }, [layout.workspaces]);

  const goToSession = useCallback(
    (sessionId: SessionId) => {
      const location = findSessionLocation(layout.workspaces, sessionId);
      if (!location || launchRefuses("goToSession")) return;
      void activateWorkspace(location.workspaceId);
      void activateTab(location.tabId);
    },
    [layout.workspaces, launchRefuses],
  );

  // "Abrir no TYBA" do rodapé das Configurações: o `config.toml` abre no
  // editor do próprio TYBA, numa sessão na pasta dele — a tela de Arquivos só
  // abre o que está dentro da raiz de uma sessão. Reusa a sessão se ela ainda
  // estiver viva, para não empilhar uma por clique.
  const openUserConfig = useCallback(async () => {
    const file = await userConfigPath();
    if (!file) return;
    const dir = file.slice(0, file.lastIndexOf("/"));
    const title = file.slice(file.lastIndexOf("/") + 1);
    try {
      let session = sessions.find(
        (s) => s.title === title && !isFinishedStatus(s.status),
      );
      if (!session) {
        session = await createSession({
          kind: { type: "shell" },
          cwd: dir,
          title,
          cols: 100,
          rows: 30,
        });
        const fresh = session;
        setSessions((prev) => upsertSession(prev, fresh));
        await createWorkspace(title, dir, fresh.id);
      } else {
        goToSession(session.id);
      }
      await openEditorTab(file, undefined, { session: session.id });
    } catch (e) {
      toastError(t("editorOpenError"), e);
    }
  }, [sessions, goToSession, t]);

  /**
   * Salto do quadro: além do workspace e da aba, foca o painel.
   *
   * O `goToSession` acima para na aba, e numa aba dividida isso deixa o cursor
   * no painel errado — o quadro já sabe qual é o painel, então não há motivo
   * para chegar perto e não chegar.
   */
  const jumpToAgent = useCallback(
    (sessionId: SessionId, place: SessionPlace) => {
      goToSession(sessionId);
      if (launchBlocks("goToSession")) return;
      void focusPane(place.paneId).catch(() => {});
    },
    [goToSession, launchBlocks],
  );

  // Linha de subagente na gaveta (4E): abre o detalhe dele na lateral,
  // troca de subagente, ou fecha quando é a linha já aberta e escolhida. A
  // linha que o detalhe só acompanha (rodada correndo) fica escolhida.
  const selectSubagent = useCallback(
    (sessionId: SessionId, agentId: string) => {
      const snap = subagentsBySession.get(sessionId);
      const open =
        sideView === `agents:${sessionId}` &&
        snap?.focused === agentId &&
        !snap.following;
      if (open && activeWorkspace) {
        void closeSideView(activeWorkspace.id).catch(() => {});
        return;
      }
      void focusSubagent(sessionId, agentId)
        .then(() => openAgentsPanel(sessionId))
        .catch(() => {});
    },
    [activeWorkspace, sideView, subagentsBySession],
  );

  // Linha de subagente no cartão da lateral: pula para o agente e abre o
  // subagente na janela Agentes. Aqui a linha nunca fecha nada.
  const openSubagentFromSidebar = useCallback(
    (sessionId: SessionId, place: SessionPlace, agentId: string) => {
      jumpToAgent(sessionId, place);
      void focusSubagent(sessionId, agentId)
        .then(() => openAgentsPanel(sessionId))
        .catch(() => {});
    },
    [jumpToAgent],
  );

  // Conta as duas seções do quadro: o agente deduzido da tela também pede alguém, e o

  // Uma lista só, consumida pelo contador e pela seção da barra lateral. Duas
  // derivações independentes do mesmo estado dariam contador e lista que
  // discordam — e é exatamente o número em cima da lista que denuncia.
  const agentRows = useMemo(
    () => boardOrder(buildAgentRows(sessions, layout, detectedAgents)),
    [sessions, layout, detectedAgents],
  );
  const agentsWaiting = useMemo(
    () => agentRows.filter(wantsAttention).length,
    [agentRows],
  );

  // Reaproveita agentRows — não recalcula buildAgentRows/boardOrder — pela
  // mesma razão do comentário acima: uma segunda derivação divergiria do
  // que a fila realmente mostra. A fila colapsa pra um pedido por sessão;
  // esconder todo pendente enquanto ela está aberta deixaria o segundo
  // pedido de uma sessão sem NENHUM ponto de ação visível.
  const agentQueueVisibleIds = useMemo(
    () => agentQueueVisibleApprovalIds(agentRows, approvals),
    [agentRows, approvals],
  );
  // Painel vermelho dentro da sessão: um pedido por sessão (o mais antigo).
  // Os que um painel NA TELA mostra saem do toast — acionável em um lugar só.
  const panelRequests = useMemo(
    () => panelRequestsBySession(approvals),
    [approvals],
  );
  const sessionPanelIds = useMemo(
    () =>
      panelVisibleApprovalIds(
        approvals,
        new Set(paneLayout?.panes.map((p) => p.session) ?? []),
      ),
    [approvals, paneLayout],
  );
  // Gaveta aberta na aba Agentes, num pane na tela: os pedidos que ela deixa
  // aprovar na linha do subagente (não-vermelhos) saem do toast. A mesma
  // derivação que a gaveta usa para desenhar — `subagentInlineApprovals` e
  // `drawerTab` —, para as duas concordarem.
  const agentsPanelIds = useMemo(() => {
    const ids = new Set<number>();
    for (const sessionId of new Set(paneLayout?.panes.map((p) => p.session) ?? [])) {
      const drawer = drawers.get(sessionId);
      if (!drawer?.open) continue;
      const subagents = subagentsBySession.get(sessionId)?.subagents ?? [];
      const tab = drawerTab({
        owner: drawer.tab,
        hasSubagents: subagents.length > 0,
        pending: pendingSubagentApprovals(sessionId, subagents, approvals),
        running: roundProgress(subagents)?.running ?? false,
        turn: sessionById.get(sessionId),
      });
      if (tab !== "agents") continue;
      for (const id of agentsPanelActionableIds(
        subagentInlineApprovals(sessionId, subagents, approvals),
      )) {
        ids.add(id);
      }
    }
    return ids;
  }, [paneLayout, drawers, subagentsBySession, approvals, sessionById]);
  // Cápsulas dos nós do grafo na tela (Permitir/Negar no próprio nó): o que
  // elas mostram sai do toast. A tela do grafo avisa e zera ao fechar.
  const [nodeCardIds, setNodeCardIds] = useState<ReadonlySet<number>>(
    () => new Set(),
  );
  const approvalHiddenIds = useMemo(
    () =>
      computeHiddenApprovalIds({
        approvals,
        notificationsOpen: inboxOpen,
        agentQueueOpen: sideView === "agent-queue",
        agentQueueVisibleIds,
        sessionPanelIds,
        agentsPanelIds,
        nodeCardIds,
      }),
    [
      approvals,
      inboxOpen,
      sideView,
      agentQueueVisibleIds,
      sessionPanelIds,
      agentsPanelIds,
      nodeCardIds,
    ],
  );

  const goToNextAttention = useCallback(() => {
    const next = nextAttention(
      agentRows,
      activeId,
    );
    if (!next) return;
    jumpToAgent(next.session.id, next.place);
  }, [agentRows, activeId, jumpToAgent]);

  const typeIntoSession = useCallback(
    async (sid: SessionId, text: string, submit: boolean) => {
      let lastError: unknown = null;
      for (let attempt = 0; attempt < 5; attempt += 1) {
        try {
          await submitRichInput(sid, text, submit);
          return;
        } catch (e) {
          lastError = e;
          await new Promise((r) => setTimeout(r, 500));
        }
      }
      throw lastError;
    },
    [],
  );

  // Sessão de AGENTE na pasta que já existe (review, conflitos): o core sobe o
  // claude com os hooks do observador — monitor, conversa, subagentes e o
  // guarda-corpo de push/merge —, como o claude digitado.
  const spawnAgentSession = useCallback(
    async (
      title: string,
      cwd: string,
      runner?: AgentRunner,
    ) => {
      const fresh = await createSession({
        kind: { type: "agent", runner: runner ?? runnerFromCommand(reviewAgent) },
        agent_command: runner ? undefined : reviewAgent,
        cwd,
        title,
        attach_existing: true,
        cols: 100,
        rows: 30,
      });
      setSessions((prev) => upsertSession(prev, fresh));
      try {
        await createWorkspace(title, cwd, fresh.id);
      } catch {
        void disposeSession(fresh.id).catch(() => {});
        throw new Error("não deu pra abrir a sessão no worktree");
      }
      // O prompt é multilinha e o submit_rich_input recusa multilinha sem
      // bracketed paste — esperar o TUI ligar o modo (DECSET 2004) é o
      // sinal exato de "composer pronto"; cold start do agente estoura
      // qualquer sleep fixo.
      for (let attempt = 0; attempt < 30; attempt += 1) {
        const bracketed = await sessionBracketedPaste(fresh.id).catch(
          () => false,
        );
        if (bracketed) break;
        await new Promise((r) => setTimeout(r, 500));
      }
      return fresh.id;
    },
    [reviewAgent],
  );

  const sendReviewToAgent = useCallback(
    async (target: Session, prompt: string) => {
      const wtPath = target.worktree?.path;
      let sid = target.id;
      const running = sessions.find(
        (s) =>
          s.id === target.id && s.status.state !== "exited" && s.status.state !== "failed",
      );
      if (!running && wtPath) {
        sid = await spawnAgentSession(target.title, wtPath);
      }
      await typeIntoSession(sid, prompt, false);
      goToSession(sid);
    },
    [sessions, goToSession, spawnAgentSession, typeIntoSession],
  );

  // Entrega C, F3: a outra metade do "some" -- dispensa manual. A metade de
  // recovery (sessão volta a `running`) mora no `useEffect` que observa
  // `sessions` logo abaixo, porque só ele já escuta status de sessão.
  const dismissRuntimeAuthAlert = useCallback((sessionId: SessionId) => {
    setRuntimeAuthAlerts((prev) => withoutAuthAlert(prev, sessionId));
  }, []);

  // Pergunta ao core, uma vez por sessão candidata, se dá pra retomar a conversa
  // nativa daquele agente. Quem decide é ele: só o core sabe se o id foi
  // capturado, se o binário continua no PATH e se a pasta sobreviveu. Enquanto
  // não responder `true`, nada aparece — convite que abre em erro é pior que
  // convite nenhum.
  const askedResume = useRef<Set<SessionId>>(new Set());
  useEffect(() => {
    let alive = true;
    for (const id of resumeCandidates(sessions)) {
      if (askedResume.current.has(id)) continue;
      askedResume.current.add(id);
      void canResumeAgentSession(id)
        .then((ok) => {
          if (alive) setResumableAgents((prev) => new Map(prev).set(id, ok));
        })
        .catch(() => {
          // Falha na pergunta é "não": silêncio, nunca convite.
          if (alive) setResumableAgents((prev) => new Map(prev).set(id, false));
        });
    }
    return () => {
      alive = false;
    };
  }, [sessions]);

  const resumingAgents = useRef<Set<SessionId>>(new Set());
  const resumeAgentConversation = useCallback(
    async (sessionId: SessionId) => {
      if (resumingAgents.current.has(sessionId)) return;
      resumingAgents.current.add(sessionId);
      try {
        const fresh = await resumeAgentSession(sessionId);
        // A sessão volta viva com o MESMO id — é a mesma conversa, e o pane já
        // aponta para ela. Escrita direta, e não pelo `session://status`: aquele
        // listener recusa de propósito a volta de "encerrada" para "rodando".
        setSessions((prev) =>
          prev.map((s) => (s.id === fresh.id ? fresh : s)),
        );
        // O PTY é outro, então a assinatura de saída do anterior morreu com ele.
        // Trocar a `key` remonta o TerminalView, que reata e começa com a tela
        // limpa em vez de escrever o agente novo embaixo do "sessão encerrada".
        setPaneEpochs((prev) =>
          new Map(prev).set(sessionId, (prev.get(sessionId) ?? 0) + 1),
        );
        askedResume.current.delete(sessionId);
        setResumableAgents((prev) => {
          const next = new Map(prev);
          next.delete(sessionId);
          return next;
        });
        goToSession(sessionId);
      } catch (e) {
        toastError(t("agentResumeFailed"), translateError(e, t));
      } finally {
        resumingAgents.current.delete(sessionId);
      }
    },
    [goToSession, t],
  );

  const dismissResumeInvite = useCallback((sessionId: SessionId) => {
    setDismissedResumeInvites((prev) => new Set(prev).add(sessionId));
  }, []);

  // Shell restaurado: o convite e a retomada são do core (ele digita o
  // `claude --resume` no próprio shell). Aqui só a intenção e o erro.
  const resumeShellClaude = useCallback(
    async (sessionId: SessionId) => {
      try {
        await resumeShellConversation(sessionId);
        goToSession(sessionId);
      } catch (e) {
        toastError(t("agentResumeFailed"), translateError(e, t));
      }
    },
    [goToSession, t],
  );

  // Sessão com agente vivo recebe o prompt direto; sessão plain (ou morta)
  // ganha uma sessão de agente nova apontada pro repo conflitado.
  const resolveConflictsWithAgent = useCallback(
    async (target: Session, state: ConflictState) => {
      const prompt = buildConflictPrompt(state);
      const alive = sessions.find(
        (s) =>
          s.id === target.id && s.status.state !== "exited" && s.status.state !== "failed",
      );
      const cmd = sessionCommandsRef.current[target.id];
      let sid = target.id;
      if (!alive || !cmd?.running || !cmd.agent_match) {
        sid = await spawnAgentSession(target.title, state.root);
      }
      await typeIntoSession(sid, prompt, false);
      goToSession(sid);
    },
    [sessions, goToSession, spawnAgentSession, typeIntoSession],
  );

  const sessionIds = useMemo(
    () =>
      sessions
        .map((s) => s.id)
        .sort()
        .join("\n"),
    [sessions],
  );

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    for (const id of sessionIds.split("\n").filter(Boolean)) {
      void onSessionStatus(id, (session) => {
        setSessions((prev) => {
          const current = prev.find((c) => c.id === id);
          if (!current) return prev;
          const merged = mergeSessionUpdate(current, session);
          if (!merged) return prev;
          return prev.map((c) => (c.id === id ? merged : c));
        });
      }).then((un) => (disposed ? un() : unlisteners.push(un)));
    }
    return () => {
      disposed = true;
      unlisteners.forEach((un) => un());
    };
  }, [sessionIds]);

  const [sessionCommands, setSessionCommands] = useState<
    Record<string, SessionCommand>
  >({});
  const sessionCommandsRef = useRef<Record<string, SessionCommand>>({});
  useEffect(() => {
    sessionCommandsRef.current = sessionCommands;
  }, [sessionCommands]);
  // Shell que rodou `ssh` à mão ESTÁ num Host: qual, quem decide é o core
  // (`ssh_typed_host`). Aqui só se guarda a resposta por comando vivo, e se
  // pergunta de novo quando os comandos ou o cadastro mudam.
  const runningKey = useMemo(
    () => JSON.stringify(runningCommands(sessionCommands)),
    [sessionCommands],
  );
  const [typedSshHostIds, setTypedSshHostIds] = useState<
    Record<string, string | null>
  >({});
  useEffect(() => {
    let stale = false;
    const commands: string[] = JSON.parse(runningKey);
    void Promise.all(
      commands.map((c) =>
        sshTypedHost(c).then(
          (id) => [c, id] as const,
          () => [c, null] as const,
        ),
      ),
    ).then((entries) => {
      if (!stale) setTypedSshHostIds(Object.fromEntries(entries));
    });
    return () => {
      stale = true;
    };
  }, [runningKey, sshHosts]);
  const [sessionCwds, setSessionCwds] = useState<Record<string, SessionCwd>>(
    {},
  );
  // v7, decisão 13 do R2: o daemon lista cada sessão pelo nome da aba.
  useDaemonLabels(layout.workspaces, sessions, sessionCwds, paneEpochs);
  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    for (const id of sessionIds.split("\n").filter(Boolean)) {
      void onSessionCommand(id, (payload) => {
        // A limpeza do terminal ao vivo NÃO mora aqui.
        //
        // Ela morava, e chegava adiantada: este evento vem por um canal e os
        // bytes por outro, então limpava-se uma tela onde o eco do comando
        // ainda não tinha chegado — e ele aparecia logo depois. Agora o próprio
        // fluxo de bytes traz a limpeza, no lugar exato do `133;C`.
        setSessionCommands((prev) => ({ ...prev, [id]: payload }));
      }).then((un) => {
        if (disposed) return un();
        unlisteners.push(un);
        // Consulta além de assinar, e só depois de assinar: o religar do
        // daemon anuncia o comando em curso no boot, antes deste listener
        // existir. Ver `adoptQueriedCommand`.
        void sessionCommand(id)
          .then((queried) => {
            if (!disposed) {
              setSessionCommands((prev) => adoptQueriedCommand(prev, id, queried));
            }
          })
          .catch(() => {});
      });
      void onSessionCwd(id, (payload) =>
        setSessionCwds((prev) =>
          prev[id]?.cwd === payload.cwd &&
          prev[id]?.canonical === payload.canonical
            ? prev
            : { ...prev, [id]: payload },
        ),
      ).then((un) => (disposed ? un() : unlisteners.push(un)));
      void sessionCwd(id)
        .then((cwd) => {
          if (disposed || !cwd) return;
          setSessionCwds((prev) => (prev[id] ? prev : { ...prev, [id]: cwd }));
        })
        .catch(() => {});
    }
    return () => {
      disposed = true;
      unlisteners.forEach((un) => un());
    };
  }, [sessionIds]);

  // --- SSH Session integrada: o plano da sessão e os chips do servidor ---

  /** O que o core decidiu para cada SSH Session (`ssh://integration`). */
  const [integrations, setIntegrations] = useState<Record<string, Integration>>(
    {},
  );
  /**
   * Os chips do servidor. `null` é resposta: não há canal (regra 25), e o chip
   * some em vez de ficar carregando para sempre.
   */
  const [remoteChips, setRemoteChips] = useState<
    Record<string, RemoteChips | null>
  >({});
  /**
   * Por onde cada sessão fala, dito pelo core (`session://transport`).
   *
   * Vive aqui, e não no pane: o anúncio sai uma vez, e um pane que ainda não
   * montou (sessão sem painel em aba nenhuma) perderia o evento e montaria
   * depois achando que o transporte é cru.
   */
  const [transports, setTransports] = useState<
    Record<string, SessionTransport>
  >({});
  /** O comando remoto que o core confirmou ser um agente (regra 26). */
  const [remoteAgents, setRemoteAgents] = useState<Record<string, string>>({});
  // O que já foi PERGUNTADO, que não é o que foi confirmado: sem isto, um
  // comando longo que não é agente seria reperguntado a cada evento de comando
  // de qualquer sessão.
  const remoteAgentAsked = useRef<Record<string, string>>({});

  /**
   * Guarda o plano só quando ele muda de fato.
   *
   * O puxão inicial responde por sessão, e um objeto novo a cada resposta
   * remontaria os ouvintes de bloco (que dependem deste mapa) uma vez por
   * sessão SSH aberta.
   */
  const rememberIntegration = useCallback(
    (id: SessionId, integration: Integration) =>
      setIntegrations((prev) => {
        const old = prev[id];
        if (
          old?.state === integration.state &&
          old.reason === integration.reason &&
          (old.detail ?? null) === (integration.detail ?? null)
        ) {
          return prev;
        }
        return { ...prev, [id]: integration };
      }),
    [],
  );

  const sshSessionIds = sessions
    .filter((s) => s.kind.type === "ssh")
    .map((s) => s.id)
    .join("\n");

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    for (const id of sshSessionIds.split("\n").filter(Boolean)) {
      void onSessionIntegration(id, (integration) =>
        rememberIntegration(id, integration),
      ).then((un) => (disposed ? un() : unlisteners.push(un)));
      // Puxão além da assinatura: o evento sai no spawn, antes deste listener
      // existir, e sem ele o pane ficaria sem a linha de explicação.
      void fetchSessionIntegration(id)
        .then((integration) => {
          if (disposed || !integration) return;
          rememberIntegration(id, integration);
        })
        .catch(() => {});
      void onSessionRemoteChips(id, (chips) =>
        setRemoteChips((prev) => ({ ...prev, [id]: chips })),
      ).then((un) => (disposed ? un() : unlisteners.push(un)));
      void sessionRemoteChips(id)
        .then((chips) => {
          if (disposed) return;
          setRemoteChips((prev) => (prev[id] ? prev : { ...prev, [id]: chips }));
        })
        .catch(() => {});
    }
    return () => {
      disposed = true;
      unlisteners.forEach((un) => un());
    };
  }, [sshSessionIds, rememberIntegration]);

  const sessionIdsForTransport = sessions.map((s) => s.id).join("\n");

  /**
   * Por onde cada sessão fala.
   *
   * De todas as sessões, não só as SSH: quem decide o transporte é o core, e a
   * tela não deduz "é de controle" a partir do tipo da sessão nem da
   * integração. O que muda com isto é quem responde às consultas do terminal —
   * ver `silenceReply`.
   */
  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    for (const id of sessionIdsForTransport.split("\n").filter(Boolean)) {
      void onSessionTransport(id, (announced) =>
        setTransports((prev) => {
          const next = nextTransport(prev[id] ?? INITIAL_TRANSPORT, announced);
          return prev[id] === next ? prev : { ...prev, [id]: next };
        }),
      ).then((un) => (disposed ? un() : unlisteners.push(un)));
    }
    return () => {
      disposed = true;
      unlisteners.forEach((un) => un());
    };
  }, [sessionIdsForTransport]);

  /**
   * Regra 26: quem diz que o comando remoto é um agente é o core.
   *
   * Uma pergunta por comando que COMEÇA numa sessão SSH — o matcher vive lá,
   * junto do resto do app, e o front não reimplementa a lista de agentes.
   */
  useEffect(() => {
    let disposed = false;
    for (const id of sshSessionIds.split("\n").filter(Boolean)) {
      const command = sessionCommands[id];
      if (!command?.running || !command.command) continue;
      const asked = command.command;
      if (remoteAgentAsked.current[id] === asked) continue;
      remoteAgentAsked.current[id] = asked;
      void remoteAgentWithoutJail(id, asked)
        .then((isAgent) => {
          if (disposed || !isAgent) return;
          setRemoteAgents((prev) =>
            prev[id] === asked ? prev : { ...prev, [id]: asked },
          );
        })
        .catch(() => {});
    }
    return () => {
      disposed = true;
    };
  }, [sshSessionIds, sessionCommands]);

  useEffect(() => {
    const live = new Set(sessions.map((s) => s.id));
    const prune = <T,>(prev: Record<string, T>): Record<string, T> => {
      const stale = Object.keys(prev).filter((id) => !live.has(id));
      if (stale.length === 0) return prev;
      const next = { ...prev };
      for (const id of stale) delete next[id];
      return next;
    };
    setSessionCommands(prune);
    setSessionCwds(prune);
    setIntegrations(prune);
    setRemoteChips(prune);
    setRemoteAgents(prune);
    for (const id of Object.keys(remoteAgentAsked.current)) {
      if (!live.has(id)) delete remoteAgentAsked.current[id];
    }
  }, [sessions]);

  const [activeGitStatus, setActiveGitStatus] = useState<
    SessionGitStatus | null | undefined
  >(undefined);
  // O cwd da sessão ativa chega por evento (onSessionCwd) — usar como
  // dependência dispara o snapshot na hora do `cd`, em vez de esperar o
  // próximo tick do poll de 4s. O poll continua cobrindo mudanças que não
  // trocam de diretório (commit, stage) sem evento próprio.
  const activeCwdKey = activeId
    ? (sessionCwds[activeId]?.canonical ?? sessionCwds[activeId]?.cwd ?? null)
    : null;
  // O mesmo, para qualquer sessão: cada painel tem a própria linha, e o cwd do
  // rodapé dela e o escopo do histórico são os da sessão DELA.
  const cwdKeyOf = (id: SessionId) =>
    sessionCwds[id]?.canonical ?? sessionCwds[id]?.cwd ?? null;
  const statusSessionRef = useRef<SessionId | null>(null);
  useEffect(() => {
    if (!activeId) {
      setActiveGitStatus(null);
      statusSessionRef.current = null;
      return;
    }
    if (statusSessionRef.current !== activeId) {
      setActiveGitStatus(undefined);
      statusSessionRef.current = activeId;
    }
    let cancelled = false;
    const id = activeId;
    const check = () => {
      void sessionGitStatus(id)
        .then((status) => {
          if (!cancelled) setActiveGitStatus(status);
        })
        .catch(() => {
          if (!cancelled) setActiveGitStatus(null);
        });
    };
    check();
    const timer = window.setInterval(check, 4000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [activeId, activeCwdKey]);
  const gitTone = gitIconTone(activeGitStatus);

  const activeSession = activeId ? sessionById.get(activeId) : undefined;

  // "Passar para outro agente" na paleta (H4): só na sessão ativa de claude
  // ou codex (inclusive o agente livre que o probe achou no shell); runner
  // custom fica de fora.
  const activeDetected = activeId ? (detectedBySession.get(activeId) ?? null) : null;
  const activeHandoffFrom = !activeSession
    ? null
    : activeSession.kind.type === "agent"
      ? handoffSource(activeSession.kind.runner)
      : activeSession.kind.type === "shell"
        ? handoffSource(activeDetected?.kind)
        : null;
  const paletteHandoff =
    activeSession && activeHandoffFrom
      ? (() => {
          const ready = handoffReady(activeSession);
          const turn = activeSession.last_turn;
          const from = activeHandoffFrom;
          const time = turn
            ? new Date(turn.started_at_ms).toLocaleTimeString(i18n.language, {
                hour: "2-digit",
                minute: "2-digit",
              })
            : "";
          return {
            disabled: !ready,
            detail: ready ? t("handoffPaletteFrom", { agent: from, time }) : t("handoffPaletteWait"),
            onRun: () => {
              if (turn) requestHandoff({ sessionId: activeSession.id, from, turn });
            },
          };
        })()
      : undefined;

  // A pílula da gaveta mora no rodapé da janela (quadro GavetaPaneEstreito) e
  // mostra a sessão do pane ativo, como o nome da sessão ao lado dela.
  const footerRef = useRef<HTMLDivElement>(null);
  const pillSessionId =
    activeSession &&
    hasAgentDrawer(activeSession.kind.type, detectedBySession.has(activeSession.id))
      ? activeSession.id
      : null;
  const pillQueue = usePromptQueue(pillSessionId);
  const footerPill = useMemo(() => {
    if (!pillSessionId) return null;
    const drawer = drawers.get(pillSessionId) ?? null;
    const subagents = subagentsBySession.get(pillSessionId)?.subagents ?? [];
    const open = drawer?.open ?? false;
    return {
      queueCount: pillQueue?.prompts.length ?? 0,
      agents: drawerPill(
        subagents,
        pendingSubagentApprovals(pillSessionId, subagents, approvals),
        drawer?.outcome_seen ?? false,
      ),
      turn: pillTurn(activeSession),
      // Começo do turno somado ao tempo já pausado: a pílula desconta a pausa.
      runningSince:
        activeSession && turnElapsedMs(activeSession, 0) !== null && activeSession.turn_started_at_ms != null
          ? activeSession.turn_started_at_ms + (activeSession.paused_ms ?? 0)
          : null,
      pausedAt: activeSession?.paused_at_ms ?? null,
      open,
      onToggle: () =>
        void (
          open
            ? agentsDrawerCollapse(pillSessionId)
            : agentsDrawerOpen(
                pillSessionId,
                pillOpensTab({
                  hasSubagents: subagents.length > 0,
                  pending: pendingSubagentApprovals(pillSessionId, subagents, approvals),
                  running: roundProgress(subagents)?.running ?? false,
                  queuePaused: Boolean(pillQueue?.paused),
                  turn: activeSession,
                }),
              )
        ).catch(() => {}),
    };
  }, [pillSessionId, pillQueue, drawers, subagentsBySession, approvals, activeSession]);

  // Abas de conteúdo. Editores moram na tela de Arquivos e ficam montados em
  // TODOS os workspaces enquanto a aba interna existe: o buffer não salvo é do
  // CodeMirror.
  const activeContent = parseContentView(activeTab?.view);
  const screenEditors = useMemo(
    () => allScreenEditors(layout.workspaces),
    [layout.workspaces],
  );
  // Faixa de contexto: aba de logs estruturados, ou o shell (PTY) de um
  // container local em foco.
  const containerStrip: { id: string; current: "logs" | "shell" } | null =
    activeContent?.kind === "container-logs"
      ? { id: activeContent.containerId, current: "logs" }
      : activeSession?.kind.type === "container" && !activeSession.kind.host_id
        ? { id: activeSession.kind.container_id, current: "shell" }
        : null;
  const [logsRestart, setLogsRestart] = useState<Record<string, number>>({});
  const activeCommand = activeId ? sessionCommands[activeId] : undefined;

  // Painel lateral único: os ícones do header são as abas dele, e qual está
  // aberta é o `side_view` do workspace no core — aqui só se deriva o que o
  // header mostra (regras em `lib/sidePanel`, testadas). A sessão dos painéis
  // é `fileSessionId`: numa aba de editor/diff/logs não há pane em foco, e os
  // ícones seguem valendo para a sessão dona dela.
  const activeRepoSnapshot = activeGitStatus
    ? snapshotForDir(repoSnapshots, activeGitStatus.root)
    : undefined;
  const panelIndicatorInput = {
    dockerUp,
    dockerRunning,
    gitDirty: activeGitStatus?.dirty ?? false,
  };
  const panelTabs: PanelTab[] = visiblePanels({
    hasSession: fileSessionId != null,
    isSsh: activeSession?.kind.type === "ssh",
    showDocker: showContainers,
    hasRepo: gitTone != null,
    onHostDaemon: activeSession?.kind.type === "remote",
  }).map((kind) => {
    const label = panelAriaLabel(
      kind,
      {
        ...panelIndicatorInput,
        gitChanged: activeRepoSnapshot?.status?.changed ?? null,
      },
      t,
    );
    return {
      kind,
      label,
      tooltip: label,
      shortcut: kind === "files" ? bindings.files : undefined,
      indicator: panelIndicator(kind, panelIndicatorInput),
    };
  });
  const onPanelClick = (kind: PanelKind) => {
    if (!fileSessionId || !activeWorkspace) return;
    if (panelClick(kind, sideView, fileSessionId) === "close") {
      void closeSideView(activeWorkspace.id).catch(() => {});
      return;
    }
    const open = {
      history: openHistoryPanel,
      docker: openDockerPanel,
      services: openServicesPanel,
      files: openFilesPanel,
      git: openGitPanel,
      // O Diff abre a tela de Git na seção Revisar, não um painel lateral.
      diff: openDiffContentTab,
    }[kind];
    void open(fileSessionId).catch(() => {});
  };

  useEffect(() => {
    const markSeen = () => {
      if (!document.hasFocus() || !activeId) return;
      if (sessionById.get(activeId)?.attention) {
        void sessionMarkSeen(activeId).catch(() => {});
      }
    };
    markSeen();
    window.addEventListener("focus", markSeen);
    return () => window.removeEventListener("focus", markSeen);
  }, [activeId, sessionById]);
  const richInputEligible =
    activeSession != null &&
    shouldShowRichInput(
      activeSession.kind,
      activeCommand?.agent_match ?? false,
      richInputPref,
    );
  const richInputVisible =
    activeSession != null &&
    activeId != null &&
    richInputVisibility({
      kind: activeSession.kind,
      command: activeCommand,
      pref: richInputPref,
      opened: richInputOpened.has(activeId),
      dismissed: richInputDismissed.has(activeId),
    });

  const openRichInput = useCallback((id: SessionId) => {
    setRichInputDismissed((prev) => {
      if (!prev.has(id)) return prev;
      const next = new Set(prev);
      next.delete(id);
      return next;
    });
    setRichInputOpened((prev) => (prev.has(id) ? prev : new Set(prev).add(id)));
    setRichInputFocusNonce((n) => n + 1);
  }, []);

  const closeRichInput = useCallback(
    (id: SessionId) => {
      setRichInputOpened((prev) => {
        if (!prev.has(id)) return prev;
        const next = new Set(prev);
        next.delete(id);
        return next;
      });
      dismissedCommand.current[id] = sessionCommands[id]?.command ?? null;
      setRichInputDismissed((prev) =>
        prev.has(id) ? prev : new Set(prev).add(id),
      );
      richInputFocused.current = false;
      getTerm(id)?.term.focus();
    },
    [sessionCommands],
  );

  useEffect(() => {
    const live = new Set(sessions.map((s) => s.id));
    const prune = (prev: Set<string>) => {
      if ([...prev].every((id) => live.has(id))) return prev;
      return new Set([...prev].filter((id) => live.has(id)));
    };
    setRichInputOpened(prune);
    setRichInputDismissed(prune);
  }, [sessions]);

  // A caixa é por sessão: a ativa da grade e as presas a um nó do Orbit (que
  // nunca são a ativa). Ver `richInputToUndismiss`/`richInputToAutoOpen`.
  const orbitPaneIds = Object.keys(orbitPanes).join("\n");
  useEffect(() => {
    const ids = [activeId, ...orbitPaneIds.split("\n")].filter(
      (id): id is string => Boolean(id),
    );
    const undismiss = richInputToUndismiss(
      ids,
      richInputDismissed,
      dismissedCommand.current,
      (id) => sessionCommands[id]?.command ?? null,
    );
    if (undismiss.length === 0) return;
    setRichInputDismissed((prev) => {
      const next = new Set(prev);
      for (const id of undismiss) next.delete(id);
      return next;
    });
  }, [activeId, orbitPaneIds, sessionCommands, richInputDismissed]);

  useEffect(() => {
    const ids = [activeId, ...orbitPaneIds.split("\n")].filter(
      (id): id is string => Boolean(id),
    );
    const open = richInputToAutoOpen(
      ids,
      richInputPref,
      (id) => {
        if (id === activeId) return richInputEligible;
        const s = sessionById.get(id);
        return (
          s !== undefined &&
          shouldShowRichInput(
            s.kind,
            sessionCommands[id]?.agent_match ?? false,
            richInputPref,
          )
        );
      },
      richInputAutoOpened.current,
    );
    for (const id of open) {
      richInputAutoOpened.current.add(id);
      // A do nó abre sem o pulso de foco: ele é da caixa da sessão ativa.
      if (id === activeId) openRichInput(id);
      else
        setRichInputOpened((prev) => (prev.has(id) ? prev : new Set(prev).add(id)));
    }
  }, [
    activeId,
    orbitPaneIds,
    richInputEligible,
    richInputPref,
    sessionById,
    sessionCommands,
    openRichInput,
  ]);


  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    void fetchRepoSnapshots()
      .then((all) => {
        if (cancelled) return;
        setRepoSnapshots((prev) => {
          const next = { ...prev };
          for (const snap of all) {
            if (!next[snap.root]) next[snap.root] = snap;
          }
          return next;
        });
      })
      .catch(() => {});
    void onRepoChanged((snapshot) => {
      setRepoSnapshots((prev) => ({ ...prev, [snapshot.root]: snapshot }));
    }).then((un) => {
      if (cancelled) un();
      else unlisten = un;
    });
    let unlistenReconciled: (() => void) | null = null;
    void onRepoReconciled((all) => {
      setRepoSnapshots(Object.fromEntries(all.map((snap) => [snap.root, snap])));
    }).then((un) => {
      if (cancelled) un();
      else unlistenReconciled = un;
    });
    return () => {
      cancelled = true;
      unlisten?.();
      unlistenReconciled?.();
    };
  }, []);

  const workspaceAgent = useCallback(
    (w: Workspace): string | null => {
      for (const tab of w.tabs) {
        if (!tab.root) continue;
        for (const sid of leafSessions(tab.root)) {
          const session = sessionById.get(sid);
          const label = session && runnerLabel(session.kind);
          if (label) return label;
        }
      }
      return null;
    },
    [sessionById],
  );

  const workspaceCommand = useCallback(
    (w: Workspace): string | null => {
      for (const tab of w.tabs) {
        if (!tab.root) continue;
        for (const sid of leafSessions(tab.root)) {
          const c = sessionCommands[sid];
          if (c?.running && c.command) return c.command;
        }
      }
      return null;
    },
    [sessionCommands],
  );

  // A regra mora em `lib/agentsBoard`, testada: gerenciado nunca perde para
  // observado, e o visual do observado não herda o `status` da sessão de shell
  // — que está sempre `running` e pintaria de azul um agente parado.
  const workspaceAgentStatus = useCallback(
    (w: Workspace) => agentForWorkspace(w, sessionById, detectedAgents),
    [sessionById, detectedAgents],
  );

  const workspaceCwd = useCallback(
    (w: Workspace): string | null => resolveWorkspaceCwd(w, sessionCwds)?.cwd ?? null,
    [sessionCwds],
  );

  // O nome da sessão como a lateral mostra: segue o cwd vivo (`cd` troca o
  // contexto), a não ser que o dono tenha renomeado de propósito. A migalha
  // usava `w.name`, o nome do momento em que a sessão abriu.
  const activeWorkspaceName = activeWorkspace
    ? activeWorkspace.name_locked
      ? activeWorkspace.name
      : (() => {
          const dir = workspaceCwd(activeWorkspace) ?? activeWorkspace.repo_root;
          return dir ? basename(dir) : activeWorkspace.name;
        })()
    : null;

  const titleBase =
    activeWorkspace &&
    !isConfigWorkspace(activeWorkspace) &&
    !isWorktreesWorkspace(activeWorkspace) &&
    !isConnectionsWorkspace(activeWorkspace) &&
    !isStatsWorkspace(activeWorkspace) &&
    !isAgentBoardWorkspace(activeWorkspace)
      ? (activeWorkspaceName ?? activeWorkspace.name)
      : "Tyba";
  const activeAgentRunning = activeWorkspace
    ? workspaceAgentStatus(activeWorkspace)?.session.status.state === "running"
    : false;
  const unseenAttention = useMemo(
    () =>
      gridAttention(sessions, (id) =>
        Boolean(findSessionLocation(layout.workspaces, id)),
      ),
    [sessions, layout.workspaces],
  );

  useEffect(() => {
    const win = getCurrentWindow();
    const reducedMotion = window.matchMedia(
      "(prefers-reduced-motion: reduce)",
    ).matches;
    const apply = (frame: number) => {
      void win
        .setTitle(
          windowTitle({
            // Item 21 (Q2): com 2+ janelas o título nativo (Mission Control,
            // ⌘`, menu Janela) também leva o nome da janela.
            base: headerName ? `${titleBase} — ${headerName}` : titleBase,
            running: activeAgentRunning,
            attention: unseenAttention,
            frame,
            reducedMotion,
          }),
        )
        .catch(() => {});
    };
    apply(0);
    if (!activeAgentRunning || reducedMotion) return;
    let frame = 0;
    const timer = window.setInterval(() => {
      frame = (frame + 1) % SPINNER_FRAMES.length;
      apply(frame);
    }, SPINNER_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [titleBase, headerName, activeAgentRunning, unseenAttention]);

  const workspaceGitDir = useCallback(
    (w: Workspace): string | null => workspaceMatchDir(w, sessionCwds),
    [sessionCwds],
  );

  // Ver `toolbarBranchChip`: a decisão de rótulo/ação/"não sei" mora lá, pura e
  // testada. Aqui só se junta o estado que a tela tem.
  const toolbarBranch = useMemo(() => {
    return toolbarBranchChip({
      session: activeSession
        ? {
            id: activeSession.id,
            worktree: activeSession.worktree?.path ?? null,
            alive: !isFinishedStatus(activeSession.status),
            cwd: sessionCwds[activeSession.id]?.canonical ?? null,
          }
        : null,
      workspaceDir: activeWorkspace ? workspaceGitDir(activeWorkspace) : null,
      snapshots: repoSnapshots,
    });
  }, [
    activeSession,
    activeWorkspace,
    repoSnapshots,
    sessionCwds,
    workspaceGitDir,
  ]);

  // De onde os chips da barra vêm (regra 23). Numa SSH Session, do SERVIDOR —
  // a decisão mora em `toolbarChips`, testada; aqui só se junta o estado.
  const activeChips = useMemo(
    () =>
      toolbarChips({
        // A do daemon de um host também: o disco daqui não é o de lá (R2).
        remote: activeSession?.kind.type === "ssh" || activeSession?.kind.type === "remote",
        chips: activeId ? remoteChips[activeId] : undefined,
        local: {
          cwd: activeWorkspace ? workspaceCwd(activeWorkspace) : null,
          branch: toolbarBranch,
          snapshot: (() => {
            const dir = activeWorkspace ? workspaceGitDir(activeWorkspace) : null;
            return dir ? snapshotForDir(repoSnapshots, dir) : undefined;
          })(),
        },
      }),
    [
      activeId,
      activeSession,
      activeWorkspace,
      remoteChips,
      repoSnapshots,
      toolbarBranch,
      workspaceCwd,
      workspaceGitDir,
    ],
  );

  // Sessão SSH roda o `ssh` localmente: o cwd do processo fica no home e nunca
  // reflete o `cd` do outro lado. Mostrar caminho local seria mentira — o que
  // localiza o usuário é o destino.
  // A sessão SSH é um contexto, não uma janela solta: o que nasce dentro dela
  // (split, tab, "+" do grupo) herda a conexão em vez de cair num shell local.
  const workspaceSshHostId = useCallback(
    (w: Workspace | null | undefined): string | null => {
      if (!w) return null;
      for (const tab of w.tabs) {
        if (!tab.root) continue;
        for (const sid of leafSessions(tab.root)) {
          const kind = sessionById.get(sid)?.kind;
          if (kind?.type === "ssh") return kind.host_id;
          // Container do host: o `sh` de dentro não fala OSC 133, então o
          // vínculo vem do próprio kind — sem ele o split cai no shell local.
          if (kind?.type === "container" && kind.host_id) return kind.host_id;
          // Shell que rodou `ssh` à mão não É uma SSH Session — ele ESTÁ numa.
          // Derivar do comando vivo dá o mesmo contexto e se desfaz sozinho no
          // exit, em vez de deixar a sessão mentindo que é remota.
          const cmd = sessionCommands[sid];
          if (cmd?.running && cmd.command) {
            const hostId = typedSshHostIds[cmd.command];
            if (hostId) return hostId;
          }
        }
      }
      return null;
    },
    [sessionById, sessionCommands, typedSshHostIds],
  );

  // Sessão num aparelho pareado do tailnet (`remote` com `tailnet:`): também é
  // um contexto, mas não SSH — nada do caminho de Host vale para ela. Fica
  // fora de `workspaceSshHostId` de propósito: quem herda pergunta primeiro
  // pelo SSH (que segue igual) e só depois por esta.
  const workspaceTailnetHostId = useCallback(
    (w: Workspace | null | undefined): string | null => {
      if (!w) return null;
      return tailnetHostOf(
        w.tabs.flatMap((tab) =>
          tab.root ? leafSessions(tab.root).map((sid) => sessionById.get(sid)?.kind) : [],
        ),
      );
    },
    [sessionById],
  );
  const tailnetDeviceList = useTailnetDeviceList();

  const workspaceSshHost = useCallback(
    (w: Workspace): string | null => {
      const id = workspaceSshHostId(w);
      if (!id) return null;
      const host = sshHosts.find((h) => h.id === id);
      if (!host) return null;
      return host.username ? `${host.username}@${host.hostname}` : host.hostname;
    },
    [workspaceSshHostId, sshHosts],
  );

  /**
   * A SSH Session que a linha da barra lateral descreve, quando há uma.
   *
   * A linha fala da aba ativa — é de lá que `resolveWorkspaceCwd` tira o cwd, e
   * portanto de lá que sairia o snapshot local. Achar uma SSH Session ali basta
   * para a fonte deixar de ser a máquina local (regra 23): errar para "remota"
   * só esconde um chip, e errar para "local" mostra a branch de outro
   * computador.
   *
   * `ssh` digitado à mão num shell local não entra (regra 27): aquela sessão É
   * local, e o repositório que ela mostra é mesmo o de cá — por isso a pergunta
   * é pelo `kind`, e não pelo Host como em `workspaceSshHostId`.
   */
  const workspaceRemoteSessionId = useCallback(
    (w: Workspace): SessionId | null => {
      const tab = w.tabs.find((tb) => tb.id === w.active_tab) ?? w.tabs[0];
      if (!tab?.root) return null;
      const focused = tab.active_pane
        ? paneSession(tab.root, tab.active_pane)
        : null;
      if (focused && sessionById.get(focused)?.kind.type === "ssh") {
        return focused;
      }
      for (const sid of leafSessions(tab.root)) {
        if (sessionById.get(sid)?.kind.type === "ssh") return sid;
      }
      return null;
    },
    [sessionById],
  );

  const detailsFor = useCallback(
    (id: string): boolean => (detailOverrides[id] ?? detailsPref) === "on",
    [detailOverrides, detailsPref],
  );

  const groupNames = useMemo(() => {
    const names = new Set<string>();
    for (const w of layout.workspaces) {
      if (w.group) names.add(w.group);
    }
    return [...names].sort((a, b) => a.localeCompare(b));
  }, [layout.workspaces]);

  // Janela separada (item 21, Q1): a lateral lista só as sessões desta
  // janela; a lista de todas fica para a busca, que acha as das outras.
  const ownWorkspaces = useMemo(
    () => windowWorkspaces(layout.workspaces, windowView),
    [layout.workspaces, windowView],
  );

  const groupWorkspaces = useCallback((workspaces: Workspace[]) => {
    const groups = new Map<string, Workspace[]>();
    const loose: Workspace[] = [];
    for (const w of workspaces) {
      if (w.group) {
        groups.set(w.group, [...(groups.get(w.group) ?? []), w]);
      } else {
        loose.push(w);
      }
    }
    return {
      groups: [...groups.entries()].sort(([a], [b]) => a.localeCompare(b)),
      loose,
    };
  }, []);

  // Grupos da barra lateral no quadro Sidebar: por tipo (este computador,
  // cada host SSH) e depois os grupos manuais. As telas cheias (Configurações,
  // Conexões…) ficam fora da lista, como sempre.
  const buildSidebarGroups = useCallback((workspaces: Workspace[]) => {
    const groupedWorkspaces = groupWorkspaces(workspaces);
    const local: Workspace[] = [];
    const byHost = new Map<string, Workspace[]>();
    const byDevice = new Map<string, Workspace[]>();
    for (const w of groupedWorkspaces.loose) {
      if (
        isConfigWorkspace(w) ||
        isWorktreesWorkspace(w) ||
        isConnectionsWorkspace(w) ||
        isStatsWorkspace(w) ||
        isAgentBoardWorkspace(w)
      )
        continue;
      const hostId = workspaceSshHostId(w);
      if (hostId) {
        byHost.set(hostId, [...(byHost.get(hostId) ?? []), w]);
        continue;
      }
      const device = workspaceTailnetHostId(w);
      if (device) byDevice.set(device, [...(byDevice.get(device) ?? []), w]);
      else local.push(w);
    }
    const out: {
      key: string;
      kind: "local" | "ssh" | "tailnet" | "manual";
      label: string;
      host: Host | null;
      /** Só no grupo `tailnet`: o `tailnet:<chave>` do aparelho. */
      device: string | null;
      color: string | null;
      list: Workspace[];
    }[] = [];
    if (local.length > 0) {
      out.push({ key: "\u0000local", kind: "local", label: "", host: null, device: null, color: null, list: local });
    }
    for (const [hostId, list] of byHost) {
      const host = sshHosts.find((h) => h.id === hostId) ?? null;
      out.push({
        key: `\u0000ssh:${hostId}`,
        kind: "ssh",
        label: host?.alias ?? host?.hostname ?? hostId,
        host,
        device: null,
        color: null,
        list,
      });
    }
    // Aparelho do tailnet: o grupo de um host, com o nome do card de Conexões.
    for (const [device, list] of byDevice) {
      out.push({
        key: `\u0000tailnet:${device}`,
        kind: "tailnet",
        label: tailnetDeviceLabel(device, tailnetDeviceList, t("tailnetDeviceFallback")),
        host: null,
        device,
        color: null,
        list,
      });
    }
    for (const [name, list] of groupedWorkspaces.groups) {
      out.push({
        key: name,
        kind: "manual",
        label: name,
        host: null,
        device: null,
        color:
          hostGroups.find((g) => g.name === name)?.color ??
          list.find((w) => w.color)?.color ??
          null,
        list,
      });
    }
    return out;
  }, [
    groupWorkspaces,
    workspaceSshHostId,
    workspaceTailnetHostId,
    tailnetDeviceList,
    sshHosts,
    hostGroups,
    t,
  ]);

  const sidebarGroups = useMemo(
    () => buildSidebarGroups(ownWorkspaces),
    [buildSidebarGroups, ownWorkspaces],
  );
  // A busca da lateral acha as sessões de todas as janelas (Q1, escolha 3):
  // a de outra janela leva o nome dela e, escolhida, leva até lá.
  const allSidebarGroups = useMemo(
    () =>
      ownWorkspaces === layout.workspaces
        ? sidebarGroups
        : buildSidebarGroups(layout.workspaces),
    [buildSidebarGroups, ownWorkspaces, layout.workspaces, sidebarGroups],
  );

  const cycleWorkspace = useCallback(
    (dir: 1 | -1) => {
      // Só as desta janela: o atalho não pula para a sessão de outra.
      const list = ownWorkspaces;
      if (list.length === 0) return;
      const idx = list.findIndex((w) => w.id === layout.active_workspace);
      const next = list[(idx + dir + list.length) % list.length];
      if (next) void activateWorkspace(next.id);
    },
    [layout, ownWorkspaces],
  );

  const connectGroup = useCallback(
    async (group: HostGroup | null, hosts: Host[]) => {
      if (hosts.length === 0) return;
      const opened = await connectHostGroup(
        hosts.map((h) => h.id),
        group?.name ?? hosts[0].alias,
        group?.color ?? null,
        group?.name ?? null,
      );
      setSessions((prev) => upsertSession(prev, ...opened));
    },
    [],
  );

  // --- Broadcast: a rajada para as SSH Sessions vivas do Broadcast Set ---
  const [broadcastOn, setBroadcastOn] = useState(false);
  const [broadcastSet, setBroadcastSet] = useState<SessionId[]>([]);
  const [broadcastAsk, setBroadcastAsk] = useState<string | null>(null);
  // A linha digitada, para o core poder classificar no Enter. É reconstrução:
  // seta/tab/histórico não passam por aqui, então serve ao gate, não à verdade
  // do terminal — o que executa continua sendo o que está no prompt.
  const broadcastLine = useRef("");
  // Tecla que a reconstrução não acompanha (`↑`, Tab, Ctrl-R…) deixa a linha
  // desconhecida: o core trata como vermelha e pede confirmação.
  const broadcastLineKnown = useRef(true);
  // Colagem com quebra esperando confirmação: linhas que a quebra executaria
  // e o que sobra no prompt. Nada foi escrito nos PTYs ainda.
  const broadcastPending = useRef<{ run: string[]; rest: string } | null>(null);
  // Ligar a rajada com texto já no prompt dos panes: a linha é desconhecida.
  const toggleBroadcast = useCallback((on: boolean) => {
    const fresh = broadcastLineOnToggle(on);
    broadcastLine.current = fresh.line;
    broadcastLineKnown.current = fresh.known;
    broadcastPending.current = null;
    setBroadcastOn(on);
  }, []);

  // Só os panes do workspace ativo: rajada em sessão que você não está vendo é
  // comando disparado no escuro — metade do valor do broadcast é conferir as
  // saídas lado a lado.
  const broadcastTargets = useMemo<BroadcastTarget[]>(() => {
    if (!activeTab?.root) return [];
    const out: BroadcastTarget[] = [];
    for (const sid of leafSessions(activeTab.root)) {
      const s = sessionById.get(sid);
      if (!s) continue;
      const kind = s.kind;
      if (kind.type !== "ssh") continue;
      if (isFinishedStatus(s.status)) continue;
      if (s.connection && s.connection !== "live") continue;
      const host = sshHosts.find((h) => h.id === kind.host_id);
      if (!host) continue;
      out.push({ sessionId: s.id, alias: host.alias, color: host.color });
    }
    return out;
  }, [activeTab, sessionById, sshHosts]);

  // Semeado pelo grupo, refinado pelo usuário: alvo que some (sessão morreu)
  // sai sozinho, senão a rajada miraria um pane fantasma.
  useEffect(() => {
    const live = new Set(broadcastTargets.map((t) => t.sessionId));
    setBroadcastSet((prev) => {
      const kept = prev.filter((id) => live.has(id));
      if (kept.length > 0) return kept.length === prev.length ? prev : kept;
      return broadcastTargets.map((t) => t.sessionId);
    });
  }, [broadcastTargets]);

  const submitBroadcast = useCallback(
    async (confirmed: boolean) => {
      const pending = broadcastPending.current;
      const known = broadcastLineKnown.current && pending === null;
      if (!confirmed) {
        const shown = pending
          ? broadcastLine.current + pending.run.join("\n")
          : broadcastLine.current;
        const verdict = await broadcastSubmit(broadcastSet, shown, false, known);
        if (verdict.outcome === "needs_confirmation") {
          setBroadcastAsk(
            verdict.line_known ? verdict.command : t("broadcastLineUnknown"),
          );
          return;
        }
      } else if (pending) {
        // Colagem confirmada: cada linha sai como texto + Enter confirmado — o
        // core recusa quebra de linha no write, então o Enter é sempre dele.
        for (const line of pending.run) {
          if (line) await broadcastWrite(broadcastSet, line);
          await broadcastSubmit(broadcastSet, line, true, false);
        }
        if (pending.rest) await broadcastWrite(broadcastSet, pending.rest);
      } else {
        await broadcastSubmit(broadcastSet, broadcastLine.current, true, known);
      }
      broadcastPending.current = null;
      broadcastLine.current = pending?.rest ?? "";
      broadcastLineKnown.current = true;
      setBroadcastAsk(null);
    },
    [broadcastSet, t],
  );

  const handleBroadcastInput = useCallback(
    (data: string): boolean => {
      if (!broadcastOn || broadcastSet.length === 0) return false;
      const input = classifyBroadcastInput(data);
      switch (input.kind) {
        case "enter":
          void submitBroadcast(false).catch(() => {});
          return true;
        case "run_unknown":
          broadcastLineKnown.current = false;
          void submitBroadcast(false).catch(() => {});
          return true;
        case "paste_lines":
          broadcastPending.current = { run: input.run, rest: input.rest };
          void submitBroadcast(false).catch(() => {});
          return true;
        case "backspace":
          broadcastLine.current = broadcastLine.current.slice(0, -1);
          break;
        case "cancel":
          broadcastLine.current = "";
          broadcastLineKnown.current = true;
          break;
        case "opaque":
          broadcastLineKnown.current = false;
          break;
        case "text":
          broadcastLine.current += data;
          break;
      }
      void broadcastWrite(broadcastSet, data).catch((e) => {
        console.error("broadcast", e);
      });
      return true;
    },
    [broadcastOn, broadcastSet, submitBroadcast],
  );

  const splitActive = useCallback(
    async (kind: SplitKind) => {
      if (!activeWorkspace || !activeTab?.active_pane) return;
      const hostId = workspaceSshHostId(activeWorkspace);
      // Aparelho do tailnet: o split abre outra sessão lá (o caminho do R2),
      // nunca SSH com esse id nem um shell local.
      const device = hostId ? null : workspaceTailnetHostId(activeWorkspace);
      if (device) {
        let session: Session;
        try {
          session = await remoteSessionCreate(device, 80, 24);
        } catch (e) {
          toastError(t("remoteOpenFailed"), translateError(e, t));
          return;
        }
        setSessions((prev) => applySessionFromCommand(prev, session));
        try {
          await splitPane(activeTab.active_pane as string, kind, session.id);
        } catch {
          void disposeSession(session.id).catch(() => {});
        }
        return;
      }
      const session = await createSession({
        kind: hostId ? { type: "ssh", host_id: hostId } : { type: "shell" },
        cwd: hostId ? undefined : (activeWorkspace.repo_root ?? undefined),
        inherit_cwd_from: hostId ? undefined : (activeId ?? undefined),
        cols: 80,
        rows: 24,
      });
      setSessions((prev) => upsertSession(prev, session));
      try {
        await splitPane(activeTab.active_pane as string, kind, session.id);
      } catch {
        void disposeSession(session.id).catch(() => {});
      }
    },
    [activeWorkspace, activeTab, activeId, workspaceSshHostId, workspaceTailnetHostId, t],
  );

  const cyclePane = useCallback(() => {
    if (!activeTab || !fullPaneLayout || fullPaneLayout.panes.length < 2) return;
    const idx = fullPaneLayout.panes.findIndex(
      (p) => p.pane === activeTab.active_pane,
    );
    const next = fullPaneLayout.panes[(idx + 1) % fullPaneLayout.panes.length];
    if (next) void focusPane(next.pane);
  }, [activeTab, fullPaneLayout]);

  const cycleTab = useCallback(
    (dir: 1 | -1) => {
      if (!activeWorkspace || activeWorkspace.tabs.length < 2) return;
      const idx = activeWorkspace.tabs.findIndex(
        (tab) => tab.id === activeWorkspace.active_tab,
      );
      const next =
        activeWorkspace.tabs[
          (idx + dir + activeWorkspace.tabs.length) %
            activeWorkspace.tabs.length
        ];
      if (next) void activateTab(next.id);
    },
    [activeWorkspace],
  );

  // Foco por direção: o vizinho é calculado no core (`focus_direction`).
  const focusPaneInDirection = useCallback(
    (dir: "left" | "right" | "up" | "down") => {
      void focusDirection(dir).catch(() => {});
    },
    [],
  );

  // Recusa de mover (quadro Z5b): o último pane da sessão não sai dela.
  const paneArrangeFailed = useCallback((e: unknown) => {
    if (errorCode(e) === "layout.last_pane_of_workspace") {
      pushToast({
        tone: "warning",
        title: t("paneMoveRefusedTitle"),
        detail: t("paneMoveRefusedLastPane"),
      });
      return;
    }
    pushToast({ tone: "warning", title: t("paneMoveFailed") });
  }, [t]);

  const toggleZoomOf = useCallback((pane: string) => {
    void togglePaneZoom(pane).catch(() => {});
  }, []);

  const swapActiveWith = useCallback(
    (dir: "left" | "right" | "up" | "down") => {
      const pane = activeTab?.active_pane;
      if (pane) void swapPaneWithNeighbor(pane, dir).catch(paneArrangeFailed);
    },
    [activeTab, paneArrangeFailed],
  );

  const resizeActivePane = useCallback(
    (kind: SplitKind, delta: number) => {
      if (!activeTab?.root || !activeTab.active_pane) return;
      // Com um pane maximizado as divisórias estão escondidas: redimensionar
      // mexeria em proporções que ninguém vê.
      if (activeTab.zoomed) return;
      const split = findAncestorSplit(
        activeTab.root,
        activeTab.active_pane,
        kind,
      );
      if (split) void setSplitRatio(split.id, split.ratio + delta);
    },
    [activeTab],
  );

  const paneAreaRef = useRef<HTMLDivElement>(null);
  const dragThrottle = useRef(0);

  // Movimento dos painéis (dono, 2026-11-22), por FLIP: o layout vai direto
  // ao tamanho final — terminal, blocos e linha medem certo de primeira — e
  // só a imagem desliza do lugar antigo ao novo por `transform`. Animar
  // left/width de verdade fazia a lista de blocos medir o painel no meio do
  // caminho e guardar a altura errada. O arrasto do divisor não anima.
  const lastPaneRects = useRef(new Map<string, PaneRect>());
  const closingPanes = useRef(new Set<PaneId>());
  const paneDragging = useRef(false);
  // Painel novo cujo elemento ainda não montou quando o layout chegou (a
  // sessão vem depois): o `ref` do painel aplica a revelação ao montar.
  const pendingReveal = useRef(new Map<string, string>());
  useLayoutEffect(() => {
    const prev = lastPaneRects.current;
    const next = new Map<string, PaneRect>();
    for (const p of paneLayout?.panes ?? []) next.set(p.session, p);
    lastPaneRects.current = next;
    const area = paneAreaRef.current;
    if (!area || paneDragging.current) return;
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    // Painel que nasce de uma divisão: o vizinho que o continha antes diz de
    // que lado ele vem. Ele já está no lugar final e vai sendo descoberto
    // por `clip-path` junto com a borda do vizinho que recua — sem
    // `transform`, o texto não estica. Troca de aba (nenhum painel em comum)
    // fica no fade de sempre.
    const sameTab = [...next.keys()].some((k) => prev.has(k));
    for (const p of next.values()) {
      if (prev.has(p.session) || !sameTab) continue;
      const parent = [...prev.values()].find(
        (q) =>
          next.has(q.session) &&
          q.x <= p.x + 1e-6 &&
          q.y <= p.y + 1e-6 &&
          q.x + q.w >= p.x + p.w - 1e-6 &&
          q.y + q.h >= p.y + p.h - 1e-6,
      );
      const now = parent && next.get(parent.session);
      if (!now) continue;
      const from =
        now.x < p.x
          ? "inset(0 0 0 100%)"
          : now.x > p.x
            ? "inset(0 100% 0 0)"
            : now.y < p.y
              ? "inset(100% 0 0 0)"
              : "inset(0 0 100% 0)";
      const el = area.querySelector<HTMLElement>(`[data-pane-session="${p.session}"]`);
      if (el) revealPane(el, from);
      else pendingReveal.current.set(p.session, from);
    }
    for (const p of next.values()) {
      const old = prev.get(p.session);
      if (!old || (old.x === p.x && old.y === p.y && old.w === p.w && old.h === p.h)) continue;
      const el = area.querySelector<HTMLElement>(`[data-pane-session="${p.session}"]`);
      if (!el) continue;
      const dx = ((old.x - p.x) / p.w) * 100;
      const dy = ((old.y - p.y) / p.h) * 100;
      el.animate(
        [
          { transformOrigin: "0 0", transform: `translate(${dx}%, ${dy}%) scale(${old.w / p.w}, ${old.h / p.h})` },
          { transformOrigin: "0 0", transform: "none" },
        ],
        { duration: 280, easing: "cubic-bezier(0.16, 1, 0.3, 1)" },
      );
    }
  }, [paneLayout]);

  // Arrastar o pane pela alça (quadros PanesZoomTroca Z3/Z4). Só o alvo sai
  // daqui (`paneDropAt`); trocar e mover são do core.
  type PaneDragState = {
    from: string;
    label: string;
    x: number;
    y: number;
    drop: PaneDrop | null;
  };
  const paneDragRef = useRef<PaneDragState | null>(null);
  const [paneDrag, setPaneDragState] = useState<PaneDragState | null>(null);
  const setPaneDrag = (next: PaneDragState | null) => {
    paneDragRef.current = next;
    setPaneDragState(next);
  };
  const dragging = paneDrag !== null;
  useEffect(() => {
    if (!dragging) return;
    const cancel = () => {
      paneDragRef.current = null;
      setPaneDragState(null);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      cancel();
    };
    // A alça pode sumir no meio do arrasto (pane fechou, zoom): o soltar cai
    // na janela e não nela. Depois do soltar da alça (que já fez a troca),
    // isto só limpa o que sobrou. Janela sem foco também cancela.
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("pointerup", cancel);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("blur", cancel);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("pointerup", cancel);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("blur", cancel);
    };
  }, [dragging]);
  // A origem saiu da tela no meio do arrasto: cancela (some o fantasma e a
  // opacidade volta).
  useEffect(() => {
    if (paneDrag && !paneDragAlive(paneDrag.from, paneLayout?.panes ?? [])) {
      paneDragRef.current = null;
      setPaneDragState(null);
    }
  }, [paneDrag, paneLayout]);
  const paneGripHandlers = (pane: string, label: string) => {
    const point = (e: React.PointerEvent) => {
      const box = paneAreaRef.current?.getBoundingClientRect();
      if (!box || box.width === 0 || box.height === 0) return null;
      const x = e.clientX - box.left;
      const y = e.clientY - box.top;
      return { x, y, px: (x / box.width) * 100, py: (y / box.height) * 100 };
    };
    return {
      onPointerDown: (e: React.PointerEvent<HTMLElement>) => {
        if (e.button !== 0) return;
        const at = point(e);
        if (!at) return;
        e.preventDefault();
        e.stopPropagation();
        e.currentTarget.setPointerCapture(e.pointerId);
        setPaneDrag({ from: pane, label, x: at.x, y: at.y, drop: null });
      },
      onPointerMove: (e: React.PointerEvent<HTMLElement>) => {
        const current = paneDragRef.current;
        const at = point(e);
        if (!current || current.from !== pane || !at) return;
        const drop = paneDropAt(paneLayout?.panes ?? [], pane, at.px, at.py);
        setPaneDrag({ ...current, x: at.x, y: at.y, drop });
      },
      onPointerUp: () => {
        const current = paneDragRef.current;
        setPaneDrag(null);
        const drop = current?.from === pane ? current.drop : null;
        if (!drop) return;
        const done =
          drop.kind === "swap"
            ? swapPanes(pane, drop.pane)
            : movePane(pane, drop.pane, drop.side);
        void done.catch(paneArrangeFailed);
      },
      onPointerCancel: () => setPaneDrag(null),
      onLostPointerCapture: () => {
        if (paneDragRef.current?.from === pane) setPaneDrag(null);
      },
    };
  };
  // O bloco de arrumar o pane no menu do terminal (quadro Z1/Z5b). Só lê o
  // estado do core; as recusas finais também são dele.
  const paneMenuFor = (pane: string): PaneMenu | null => {
    if (!activeTab || !activeWorkspace || !fullPaneLayout) return null;
    const lonely = paneCount(fullPaneLayout) < 2;
    return {
      zoomed: activeTab.zoomed === pane,
      canZoom: !lonely,
      canSwap: !lonely,
      canMove: !(lonely && activeWorkspace.tabs.length === 1),
      canNewTab: !lonely,
      zoomCombo: formatCombo(bindings.paneZoom),
      swapHint: swapHintLabel(bindings),
      tabs: activeWorkspace.tabs
        .filter((tab) => tab.id !== activeTab.id && tab.root && !tab.view)
        .map((tab) => ({
          id: tab.id,
          label: tabLabel(tab, sessionById, sessionCwds),
        })),
      onZoom: () => toggleZoomOf(pane),
      onSwap: () => void swapPaneWithNeighbor(pane, null).catch(paneArrangeFailed),
      onMoveToTab: (tab) => void movePaneToTab(pane, tab).catch(paneArrangeFailed),
    };
  };
  // O nome do pane como o cabeçalho dele mostra (agente ou título).
  const paneHeadName = (s: Session): string => {
    const detected = detectedBySession.get(s.id) ?? null;
    const command = sessionCommands[s.id]?.running
      ? (sessionCommands[s.id]?.command ?? null)
      : null;
    return (
      runnerLabel(s.kind) ??
      (detected ? agentBinaryName(detected.kind) : null) ??
      agentFromCommand(command) ??
      s.title
    );
  };

  /** Fecha um painel com saída: fade e uma escala leve em 160ms, e só então
   *  pede ao core. Se o core recusar, a animação é desfeita e o painel volta.
   *  O último painel da aba não anima (fecha a aba inteira).
   *
   *  Um painel já pedido não se pede de novo: durante a animação, e até o
   *  layout novo chegar, o painel ativo ainda é o que está saindo, e cada ⌘W
   *  a mais pedia o mesmo fechamento — o core respondia "pane não
   *  encontrado" num toast por tecla. O id só sai da lista se o core recusar,
   *  para dar para tentar de novo; id de painel nunca se repete. */
  const closePaneAnimated = useCallback(async (pane: PaneId) => {
    if (closingPanes.current.has(pane)) return;
    closingPanes.current.add(pane);
    const area = paneAreaRef.current;
    let anim: Animation | null = null;
    const rects = [...lastPaneRects.current.values()];
    const session = rects.find((r) => r.pane === pane)?.session;
    if (
      area &&
      session &&
      rects.length > 1 &&
      !window.matchMedia("(prefers-reduced-motion: reduce)").matches
    ) {
      const el = area.querySelector<HTMLElement>(`[data-pane-session="${session}"]`);
      if (el) {
        anim = el.animate(
          [
            { opacity: 1, transform: "none" },
            { opacity: 0, transform: "scale(0.985)" },
          ],
          { duration: 160, easing: "cubic-bezier(0.4, 0, 1, 1)", fill: "forwards" },
        );
        await anim.finished.catch(() => {});
      }
    }
    try {
      await closePane(pane);
    } catch (e) {
      closingPanes.current.delete(pane);
      anim?.cancel();
      throw e;
    }
  }, []);

  // Desfazer fechamento (2.2): o core guarda o pane ou a aba por um minuto,
  // parado, e avisa. O toast some quando o core diz que a espera acabou
  // (desfeito, prazo vencido, processo morto). O mapa vive num ref: trocar o
  // idioma recria os listeners, não esquece os toasts abertos.
  const parkedToasts = useRef(new Map<string, string>());
  const tRef = useRef(t);
  tRef.current = t;
  const refreshSessionsRef = useRef(refreshSessions);
  refreshSessionsRef.current = refreshSessions;
  useEffect(() => {
    const toasts = parkedToasts.current;
    const offParked = onParked((notice) => {
      const tr = tRef.current;
      const toastId = pushToast({
        title: tr(notice.what === "tab" ? "tabClosedUndo" : "paneClosedUndo"),
        action: {
          label: tr("undoClose"),
          run: () => {
            void undoClose(notice.id)
              .then(() => {
                // O pane volta com o mesmo id: o ⌘W seguinte nele tem de
                // valer. Só a marca dele sai.
                if (notice.pane) closingPanes.current.delete(notice.pane);
              })
              .catch((e) => {
                // O segundo clique (já desfeito, prazo vencido): nada a dizer.
                if (String(e).includes("parked.gone")) return;
                toastError(tRef.current("undoCloseFailed"));
              });
          },
        },
      });
      toasts.set(notice.id, toastId);
    });
    const offUnparked = onUnparked((id) => {
      const toastId = toasts.get(id);
      toasts.delete(id);
      if (toastId) dismissToast(toastId);
      void refreshSessionsRef.current();
    });
    return () => {
      void offParked.then((off) => off());
      void offUnparked.then((off) => off());
    };
  }, []);

  const startDividerDrag = useCallback(
    (divider: DividerRect) => (e: React.PointerEvent) => {
      e.preventDefault();
      const area = paneAreaRef.current;
      if (!area) return;
      const bounds = area.getBoundingClientRect();
      paneDragging.current = true;
      const compute = (ev: PointerEvent) => {
        const pct =
          divider.kind === "v"
            ? ((ev.clientX - bounds.left) / bounds.width) * 100
            : ((ev.clientY - bounds.top) / bounds.height) * 100;
        return (pct - divider.start) / divider.length;
      };
      const move = (ev: PointerEvent) => {
        const now = Date.now();
        if (now - dragThrottle.current < 80) return;
        dragThrottle.current = now;
        void setSplitRatio(divider.split, compute(ev), false).catch(() => {});
      };
      const up = (ev: PointerEvent) => {
        window.removeEventListener("pointermove", move);
        window.removeEventListener("pointerup", up);
        void setSplitRatio(divider.split, compute(ev), true)
          .catch(() => {})
          .finally(() => {
            paneDragging.current = false;
          });
      };
      window.addEventListener("pointermove", move);
      window.addEventListener("pointerup", up);
    },
    [],
  );

  const newSession = useCallback(
    async (
      cwd: string | null,
      name: string,
      group?: string | null,
      worktreeTask?: string,
      shell?: string,
      profileMode?: ProfileMode,
    ) => {
      const session = await createSession({
        kind: { type: "shell" },
        cwd: cwd ?? undefined,
        cols: 100,
        rows: 30,
        worktree_task: worktreeTask,
        shell,
        profile_mode: profileMode,
      });
      setSessions((prev) => upsertSession(prev, session));
      try {
        const workspaceId = await createWorkspace(
          name,
          session.worktree?.path ?? cwd,
          session.id,
        );
        if (group) await setWorkspaceGroup(workspaceId, group);
      } catch {
        void disposeSession(session.id).catch(() => {});
      }
    },
    [],
  );

  // Só a janela entre o clique e a resposta do core: dali em diante quem diz
  // "conectando" é o `connection` da sessão. Quem impede a segunda sessão é o
  // core (`connect_host`), não este estado.
  const [connectRequests, setConnectRequests] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const connectingHosts = useMemo(() => {
    const ids = connectingHostIds(sessions);
    for (const id of connectRequests) ids.add(id);
    return ids;
  }, [sessions, connectRequests]);
  const liveHostSessions = useMemo(() => liveSessionsByHost(sessions), [sessions]);
  const liveDeviceSessions = useMemo(() => liveTailnetSessions(sessions), [sessions]);
  // T4g, o lado que serve: quem do tailnet está em que sessão daqui agora.
  const tailnetHereList = useTailnetHere();
  const tailnetPresent = useMemo(() => presentDevices(tailnetHereList), [tailnetHereList]);
  const tailnetVisited = useMemo(
    () => new Set(tailnetHereList.filter((h) => h.here).map((h) => h.sessionId)),
    [tailnetHereList],
  );
  const [tailnetHereOpen, setTailnetHereOpen] = useState(false);
  const dropTailnetDevice = useCallback(
    (device: string) =>
      void tailnetDropDevice(device).catch((e) =>
        toastError(t("connectionsActionFailed"), translateError(e, t)),
      ),
    [t],
  );

  // A troca no mesmo pane (quadros 1C/1D de SshTrocaNoPane): a marca no topo
  // do pane integrado e, na troca automática, o toast no pé dele. O que trocou
  // e quando vem do core (`replaced`); aqui só se mostra.
  const [swapMarks, setSwapMarks] = useState<Record<SessionId, ReplacedShell>>({});
  const [swapToasts, setSwapToasts] = useState<ReadonlySet<SessionId>>(() => new Set());
  const closeSwapToast = useCallback((id: SessionId) => {
    setSwapToasts((prev) => {
      if (!prev.has(id)) return prev;
      const next = new Set(prev);
      next.delete(id);
      return next;
    });
  }, []);

  // "Ajustar" do toast: Configurações já na seção SSH. Volta ao normal quando
  // a tela de Configurações sai.
  const [settingsSection, setSettingsSection] = useState<"ssh" | "profiles" | undefined>();
  const activeView = activeTab?.view;
  useEffect(() => {
    if (activeView !== "settings") setSettingsSection(undefined);
  }, [activeView]);
  const openSshSettings = useCallback(() => {
    setSettingsSection("ssh");
    void openViewTab("settings").catch(() => {});
  }, []);
  // Perfis (P3): "Voltar a Perfis" da aba de login.
  const openProfileSettings = useCallback(() => {
    setSettingsSection("profiles");
    void openViewTab("settings").catch(() => {});
  }, []);
  // Perfis: as duas ações do detalhe que abrem sessão. O perfil da sessão é
  // decidido pelo core (pela pasta, ou pela aba de login); aqui só se abre.
  const profileActions = useMemo(
    () => ({
      onNewSession: (profile: AccountProfileView) => {
        const dir = profileStartDir(profile.folders);
        void newSession(dir, dir ? basename(dir) : "shell");
      },
      onLogin: async (profile: AccountProfileView, account: ProfileAccount) => {
        const session = await accountProfileLogin(profile.id, account);
        setSessions((prev) => upsertSession(prev, session));
        const name = t("profileLoginTab", { account: t(loginAccountKey(account)) });
        try {
          const workspaceId = await createWorkspace(name, null, session.id);
          // Nome fixo: o automático seguiria o cwd e perderia o "Entrar · …".
          await renameWorkspace(workspaceId, name);
        } catch {
          void disposeSession(session.id).catch(() => {});
        }
      },
    }),
    [newSession, t],
  );

  // Perfil na sessão (quadro PerfilNaSessao): a lista de perfis, para o menu
  // do ponto da aba e para dizer "perfil removido". Nula até chegar.
  const [accountProfiles, setAccountProfiles] = useState<ProfileRef[] | null>(null);
  useEffect(() => {
    let alive = true;
    const load = () =>
      void listAccountProfiles()
        .then((list) => {
          if (alive) setAccountProfiles(list.map(({ id, name, color }) => ({ id, name, color })));
        })
        .catch(() => {});
    load();
    const un = onAccountProfilesChanged(load);
    return () => {
      alive = false;
      void un.then((f) => f());
    };
  }, []);
  // "Dispensar" da faixa do shell sem integração: aquela pasta naquele pane.
  // Só estado de tela.
  const [dismissedHints, setDismissedHints] = useState<ReadonlySet<string>>(() => new Set());
  // O aviso de conta do pane saiu no core: a dispensa dele cai junto.
  useEffect(() => {
    if (dismissedHints.size === 0) return;
    setDismissedHints((prev) => withoutStaleAgentDismissals(prev, sessions));
  }, [sessions, dismissedHints.size]);

  /** Troca o perfil de uma aba de shell. O core decide se reabre, se não muda
   *  nada ou se precisa confirmar (algo rodando); aqui só se pergunta e se
   *  foca a sessão nova. */
  const switchSessionProfile = useCallback(
    async (id: SessionId, mode: ProfileMode) => {
      const location = findSessionLocation(layoutRef.current.workspaces, id);
      try {
        let outcome = await setSessionProfile(id, mode);
        if (outcome.outcome === "needs_confirm") {
          let name = t("profileDefault");
          if (mode.mode === "manual" && mode.id) {
            name = accountProfiles?.find((p) => p.id === mode.id)?.name ?? name;
          } else if (mode.mode === "auto") {
            const cwd = sessionCwds[id]?.cwd;
            const [ref] = cwd ? await resolveAccountProfiles([cwd]).catch(() => [null]) : [null];
            if (ref) name = ref.name;
          }
          const ok = await requestConfirm({
            title: t("profileReopenTitle", { name }),
            detail: t("profileReopenBody", { name, running: outcome.running }),
            confirmLabel: t("profileReopenConfirm", { name }),
            destructive: true,
          });
          if (!ok) return;
          outcome = await setSessionProfile(id, mode, true);
        }
        if (outcome.outcome === "reopened") {
          await refreshSessions();
          if (location) {
            void activateWorkspace(location.workspaceId);
            void activateTab(location.tabId);
          }
        }
      } catch (e) {
        toastError(t("profileSwitchFailed"), translateError(e, t));
      }
    },
    [accountProfiles, refreshSessions, sessionCwds, t],
  );

  /** `replace`: o shell do `ssh` digitado que a sessão integrada substitui. */
  const connectToHost = useCallback(async (host: Host, replace: SessionId | null = null) => {
    setConnectRequests((prev) => new Set(prev).add(host.id));
    try {
      const result = await connectHost(host.id, replace);
      if (result.type === "opened") {
        const { session, replaced } = result;
        setSessions((prev) =>
          prev.some((s) => s.id === session.id) ? prev : [...prev, session],
        );
        if (replaced) {
          setSwapMarks((prev) => ({ ...prev, [session.id]: replaced }));
          if (replaced.auto) setSwapToasts((prev) => new Set(prev).add(session.id));
          // O shell foi encerrado no core: a lista dele sai daqui também.
          void refreshSessions();
        }
      }
    } catch (e) {
      console.error("connect_host", e);
      if (replace) toastError(t("connectionsActionFailed"), translateError(e, t));
    } finally {
      setConnectRequests((prev) => {
        const next = new Set(prev);
        next.delete(host.id);
        return next;
      });
    }
  }, [refreshSessions, t]);

  // R2 decisão 8: Host de senha sem conexão aberta. O cartão fica no pane de
  // onde se pediu, até abrir a aba SSH ou fechar; nada pede nem guarda senha.
  const [passwordNote, setPasswordNote] = useState<
    { sessionId: SessionId; hostId: string; passphrase: boolean } | null
  >(null);

  // Decisão 3: as abas de host que já tinham outro TYBA ao abrir (o core
  // guarda; aqui só o espelho para desenhar a faixa e pedir confirmação).
  const [remoteElsewhere, setRemoteElsewhere] = useState<ReadonlySet<SessionId>>(new Set());
  const refreshRemoteElsewhere = useCallback(() => {
    void remoteElsewhereSessions()
      .then((ids) => setRemoteElsewhere(new Set(ids)))
      .catch(() => {});
  }, []);
  useEffect(() => {
    if (bootReady) refreshRemoteElsewhere();
  }, [bootReady, refreshRemoteElsewhere]);
  // Decisão 10: "Entendi" na âmbar vale para a sessão e para a faixa que
  // estava na tela (S1, escolha 4); "Não avisar em <host>" e o "Entendi" da
  // verde (uma vez por host) ficam gravados por Host.
  const [guardDismissed, setGuardDismissed] = useState<
    ReadonlyMap<SessionId, ReadonlySet<RemoteGuardBar>>
  >(new Map());
  // Uma chave por Host, que o core esquece quando o destino muda (S3).
  const [guardQuietHosts, setGuardQuietHosts] = useState<ReadonlySet<string>>(new Set());
  const [guardSeenHosts, setGuardSeenHosts] = useState<ReadonlySet<string>>(new Set());
  // Ordem das leituras e escritas: um "Não avisar" clicado depois que a
  // leitura começou não some quando ela volta (gate do R2).
  const guardQuietSeq = useRef(0);
  const guardQuietWrites = useRef(new Map<string, number>());
  const guardSeenWrites = useRef(new Map<string, number>());
  useEffect(() => {
    if (!bootReady) return;
    let alive = true;
    const started = ++guardQuietSeq.current;
    const read = (key: (id: string) => string) =>
      Promise.all(
        sshHosts.map((h) =>
          getPref(key(h.id))
            .then((v) => (v === "1" ? h.id : null))
            .catch(() => null),
        ),
      );
    const merge =
      (writes: Map<string, number>, ids: (string | null)[]) =>
      (prev: ReadonlySet<string>) => {
        const next = new Set(ids.filter((x): x is string => x !== null));
        for (const id of prev) {
          if ((writes.get(id) ?? 0) > started) next.add(id);
        }
        return next;
      };
    void read(remoteGuardQuietKey).then((ids) => {
      if (alive) setGuardQuietHosts(merge(guardQuietWrites.current, ids));
    });
    void read(remoteGuardHookedSeenKey).then((ids) => {
      if (alive) setGuardSeenHosts(merge(guardSeenWrites.current, ids));
    });
    return () => {
      alive = false;
    };
  }, [bootReady, sshHosts]);
  const quietGuardOn = useCallback((hostId: string) => {
    guardQuietWrites.current.set(hostId, ++guardQuietSeq.current);
    setGuardQuietHosts((prev) => new Set(prev).add(hostId));
    void setPref(remoteGuardQuietKey(hostId), "1").catch(() => {});
  }, []);
  const seenGuardOn = useCallback((hostId: string) => {
    guardSeenWrites.current.set(hostId, ++guardQuietSeq.current);
    setGuardSeenHosts((prev) => new Set(prev).add(hostId));
    void setPref(remoteGuardHookedSeenKey(hostId), "1").catch(() => {});
  }, []);

  // R2: a sessão no daemon do TYBA de um Host vira uma aba (`id` nulo: uma
  // nova; senão a que já vive lá). Quem confere tudo é o core; aqui só se
  // pede e se põe a sessão devolvida numa aba.
  const openRemoteSession = useCallback(
    async (hostId: string, id: string | null) => {
      const from = activeId;
      try {
        const opened = id
          ? await remoteSessionOpen(hostId, id)
          : { session: await remoteSessionCreate(hostId, 100, 30), elsewhere: false };
        const session = opened.session;
        // Sempre: a marca do core vale para este id agora (com ou sem outro
        // TYBA), e o espelho não guarda a de uma aba fechada antes.
        refreshRemoteElsewhere();
        // Pela regra de época: a reaberta volta viva no lugar da desanexada,
        // e um encerrado que o evento já trouxe não é desfeito pela cópia.
        setSessions((prev) => applySessionFromCommand(prev, session));
        try {
          // Aberta de uma tela cheia (Conexões, Configurações…): workspace
          // próprio com o nome do host. A aba no workspace da tela o tiraria
          // da lista de telas e a sessão remota cairia em "Este computador".
          const screen =
            activeWorkspace &&
            (isConfigWorkspace(activeWorkspace) ||
              isConnectionsWorkspace(activeWorkspace) ||
              isWorktreesWorkspace(activeWorkspace) ||
              isStatsWorkspace(activeWorkspace) ||
              isAgentBoardWorkspace(activeWorkspace));
          if (screen) {
            const host = sshHosts.find((h) => h.id === hostId);
            const name = isTailnetHost(hostId)
              ? tailnetDeviceLabel(hostId, tailnetDeviceList, t("tailnetDeviceFallback"))
              : (host?.alias ?? host?.hostname ?? hostId);
            await createWorkspace(name, null, session.id);
          } else {
            await createTab(session.id, activeWorkspace?.id);
          }
        } catch (e) {
          // A nova nasceu agora: sem aba, encerra lá. A aberta segue viva
          // lá, desanexada (sem aba, ninguém a fecharia).
          if (!id) void disposeSession(session.id).catch(() => {});
          else void remoteSessionDetach(session.id).catch(() => {});
          throw e;
        }
        setPasswordNote((prev) => (prev?.hostId === hostId ? null : prev));
      } catch (e) {
        const code = errorCode(e);
        if ((code === "ssh.password_needs_session" || code === "ssh.key_needs_session") && from) {
          setPasswordNote({
            sessionId: from,
            hostId,
            passphrase: code === "ssh.key_needs_session",
          });
          return;
        }
        toastError(t("remoteOpenFailed"), translateError(e, t));
      }
    },
    [activeId, activeWorkspace, t, refreshRemoteElsewhere, sshHosts, tailnetDeviceList],
  );
  // "+" do grupo de um aparelho do tailnet: outra sessão lá, num workspace
  // novo (como o "+" do grupo SSH), e não uma aba no workspace ativo — que
  // pode ser local e mudaria de grupo.
  const newTailnetWorkspace = useCallback(
    async (device: string, name: string) => {
      let session: Session;
      try {
        session = await remoteSessionCreate(device, 100, 30);
      } catch (e) {
        toastError(t("remoteOpenFailed"), translateError(e, t));
        return;
      }
      setSessions((prev) => applySessionFromCommand(prev, session));
      try {
        await createWorkspace(name, null, session.id);
      } catch (e) {
        void disposeSession(session.id).catch(() => {});
        toastError(t("remoteOpenFailed"), translateError(e, t));
      }
    },
    [t],
  );
  // "Ir" do card do agente de uma aba de host (Inbox): a aba, se ela existe;
  // senão anexa a sessão de lá numa aba nova (decisão 8 do bloco 9).
  const goToRemote = useCallback(
    (hostId: string, sessionId: SessionId) => {
      if (findSessionLocation(layout.workspaces, sessionId)) goToSession(sessionId);
      else if (!launchRefuses("openRemote")) void openRemoteSession(hostId, sessionId);
    },
    [layout.workspaces, goToSession, openRemoteSession, launchRefuses],
  );
  const inboxHosts = useMemo(
    () => Object.fromEntries(sshHosts.map((h) => [h.id, { alias: h.alias, color: h.color }])),
    [sshHosts],
  );

  // "Desanexar" (decisão 5): a aba fecha e a sessão segue viva lá.
  const detachRemote = useCallback(
    async (id: SessionId) => {
      try {
        await remoteSessionDetach(id);
      } catch (e) {
        toastError(t("closeFailed"), translateError(e, t));
        return;
      }
      setRemoteElsewhere((prev) => {
        const next = new Set(prev);
        next.delete(id);
        return next;
      });
      await refreshSessions();
    },
    [t, refreshSessions],
  );

  // Decisão 5: fechar a aba de host com outro TYBA nela pede confirmação
  // (Cancelar · Desanexar · Encerrar). `true`: pode fechar (encerra lá).
  const [remoteCloseAsk, setRemoteCloseAsk] = useState<{
    name: string;
    host: string;
    resolve: (answer: RemoteCloseAnswer) => void;
  } | null>(null);
  const confirmCloseRemote = useCallback(
    async (ids: SessionId[]): Promise<boolean> => {
      const target = ids
        .map((id) => sessionById.get(id))
        .find(
          (x): x is Session =>
            Boolean(x && hostDaemonId(x) && remoteElsewhere.has(x.id) && !isFinishedStatus(x.status)),
        );
      if (!target) return true;
      const hostId = hostDaemonId(target) ?? "";
      const host = sshHosts.find((h) => h.id === hostId)?.alias ?? hostId;
      const answer = await new Promise<RemoteCloseAnswer>((resolve) =>
        setRemoteCloseAsk({ name: target.title, host, resolve }),
      );
      setRemoteCloseAsk(null);
      if (answer === "detach") {
        await detachRemote(target.id);
        return false;
      }
      return answer === "end";
    },
    [sessionById, remoteElsewhere, sshHosts, detachRemote],
  );

  // O `ssh` digitado que logou (`ssh-typed://detected`): o aviso no bloco vivo,
  // por sessão. O core já decidiu se ele sai (detecção, modo, negados); aqui só
  // se mostra e se responde. Nada vai para o PTY vivo.
  const [sshNotes, setSshNotes] = useState<Record<SessionId, TypedSshDetected>>({});
  const sshHostsRef = useRef(sshHosts);
  sshHostsRef.current = sshHosts;
  // A sessão integrada abre no lugar do shell que detectou o `ssh`.
  const openDetectedHost = useCallback(
    (hostId: string, replace: SessionId) => {
      const known = sshHostsRef.current.find((h) => h.id === hostId);
      if (known) {
        void connectToHost(known, replace);
        return;
      }
      void listHosts()
        .then((hosts) => {
          setSshHosts(hosts);
          const host = hosts.find((h) => h.id === hostId);
          if (host) void connectToHost(host, replace);
        })
        .catch((e) => toastError(t("connectionsActionFailed"), translateError(e, t)));
    },
    [connectToHost, t],
  );
  useEffect(() => {
    let disposed = false;
    let off: (() => void) | null = null;
    void onTypedSshDetected((e) => {
      // "Sempre abrir integrado": o core só manda `open` com host cadastrado.
      if (e.open && e.host_id) {
        openDetectedHost(e.host_id, e.session_id);
        return;
      }
      setSshNotes((prev) => ({ ...prev, [e.session_id]: e }));
    }).then((un) => (disposed ? un() : (off = un)));
    return () => {
      disposed = true;
      off?.();
    };
  }, [openDetectedHost]);
  const answerSshNote = useCallback(
    (sessionId: SessionId, action: SshNoteAction) => {
      const note = sshNotes[sessionId];
      setSshNotes((prev) => {
        const next = { ...prev };
        delete next[sessionId];
        return next;
      });
      if (!note || action === "dismiss") return;
      if (action === "never") {
        void sshTypedDeny(targetLabel(note.target)).catch((e) =>
          toastError(t("sshTypedSaveFailed"), e),
        );
        return;
      }
      if (note.host_id) {
        openDetectedHost(note.host_id, sessionId);
        return;
      }
      // "Cadastrar e abrir integrado" (1B′): cadastra com o destino detectado,
      // sem formulário, e faz a mesma troca. O formulário só volta quando o
      // cadastro direto não fecha (ex.: apelido já usado por outro host).
      const openForm = () =>
        setHostEditor({ mode: "create", prefill: hostFormFromDetected(note), connect: true });
      const input = hostInputFromDetected(note);
      if (!input) {
        openForm();
        return;
      }
      void createHost(input)
        .then((host) => void connectToHost(host, sessionId))
        .catch((e) => {
          toastError(t("connectionsActionFailed"), translateError(e, t));
          openForm();
        });
    },
    [sshNotes, openDetectedHost, connectToHost, t],
  );

  // O daemon do TYBA no host (RemotoR1, quadros 1 e 3): o core decide se o
  // cartão sai (`remote-daemon://offer`) e quando a instalação automática do
  // "Sempre" mostra o resultado (`installed_in`); aqui só se mostra e responde.
  const [daemonNotes, setDaemonNotes] = useState<Record<SessionId, PaneDaemonNote>>({});
  const daemonNotesRef = useRef(daemonNotes);
  daemonNotesRef.current = daemonNotes;
  useEffect(() => {
    let disposed = false;
    const offs: (() => void)[] = [];
    const keep = (un: () => void) => (disposed ? un() : offs.push(un));
    void onRemoteDaemonOffer((e) =>
      setDaemonNotes((prev) => ({
        ...prev,
        [e.session_id]: { kind: "offer", hostId: e.host_id, target: e.target, busy: false },
      })),
    ).then(keep);
    void onRemoteDaemonChanged((e) => {
      const pane = e.installed_in;
      if (!pane) return;
      setDaemonNotes((prev) => ({
        ...prev,
        [pane]: { kind: "installed", hostId: e.host_id, daemon: e.daemon },
      }));
    }).then(keep);
    return () => {
      disposed = true;
      offs.forEach((off) => off());
    };
  }, []);
  const answerDaemonNote = useCallback(
    (sessionId: SessionId, action: DaemonNoteAction) => {
      const note = daemonNotesRef.current[sessionId];
      if (!note) return;
      const drop = () =>
        setDaemonNotes((prev) => {
          const next = { ...prev };
          delete next[sessionId];
          return next;
        });
      const fail = (e: unknown) => toastError(t("remoteDaemonActionFailed"), translateError(e, t));
      switch (action) {
        case "install":
        case "always": {
          if (note.kind !== "offer") return;
          setDaemonNotes((prev) => ({ ...prev, [sessionId]: { ...note, busy: true } }));
          void remoteDaemonInstall(note.hostId, action === "always" ? "always" : "once")
            .then((daemon) => {
              if (daemon.checked?.daemon.state === "installed") {
                setDaemonNotes((prev) => ({
                  ...prev,
                  [sessionId]: { kind: "installed", hostId: note.hostId, daemon },
                }));
                return;
              }
              drop();
              toastError(t("remoteDaemonInstallFailed"), t(daemonRow(daemon).labelKey));
            })
            .catch((e) => {
              setDaemonNotes((prev) => ({ ...prev, [sessionId]: { ...note, busy: false } }));
              toastError(t("remoteDaemonInstallFailed"), translateError(e, t));
            });
          return;
        }
        case "never":
          drop();
          void remoteDaemonConsent(note.hostId, "never").catch(fail);
          return;
        case "quiet":
          drop();
          void remoteDaemonQuiet(note.hostId).catch(fail);
          return;
        case "not_now":
        case "got_it":
          drop();
          return;
      }
    },
    [t],
  );

  const newAgentSession = useCallback(
    async (
      cwd: string,
      name: string,
      group: string | null | undefined,
      prompt: string,
      runner: AgentRunnerId = "claude_code",
      profileMode?: ProfileMode,
    ) => {
      const readyEarly = new Set<string>();
      let onEarlyReady: ((id: string) => void) | null = null;
      let unlistenEarly: (() => void) | null = null;
      let earlyDisposed = false;
      void onAnyAgentReady((id) => {
        readyEarly.add(id);
        onEarlyReady?.(id);
      }).then((un) => {
        if (earlyDisposed) un();
        else unlistenEarly = un;
      });
      const disposeEarly = () => {
        earlyDisposed = true;
        unlistenEarly?.();
        unlistenEarly = null;
      };

      let session: Session;
      try {
        session = await createSession(
          buildAgentSessionOpts({ cwd, task: name, runner, profileMode }),
        );
      } catch (e) {
        disposeEarly();
        throw e;
      }
      setSessions((prev) => upsertSession(prev, session));
      try {
        const workspaceId = await createWorkspace(
          name,
          session.worktree?.path ?? cwd,
          session.id,
        );
        if (group) await setWorkspaceGroup(workspaceId, group);
      } catch {
        disposeEarly();
        void disposeSession(session.id).catch(() => {});
        return;
      }
      const trimmedPrompt = prompt.trim();
      if (!trimmedPrompt) {
        disposeEarly();
        return;
      }
      const cancel = scheduleAgentReadyPrompt({
        onReady: (handler) => {
          if (readyEarly.has(session.id)) handler();
          else
            onEarlyReady = (id) => {
              if (id === session.id) handler();
            };
          return disposeEarly;
        },
        paste: (submit) => {
          agentReadyCancels.current.delete(session.id);
          void typeIntoSession(session.id, trimmedPrompt, submit).catch(
            () => {},
          );
        },
        onTimeout: () => {
          agentReadyCancels.current.delete(session.id);
          setAgentReadyWarnings((prev) => ({ ...prev, [session.id]: true }));
        },
        setTimeout: (cb, ms) => window.setTimeout(cb, ms),
        clearTimeout: (h) => window.clearTimeout(h),
      });
      agentReadyCancels.current.set(session.id, () => {
        cancel();
        disposeEarly();
      });
    },
    [typeIntoSession],
  );

  useEffect(() => {
    for (const s of sessions) {
      if (!isFinishedStatus(s.status)) continue;
      const cancel = agentReadyCancels.current.get(s.id);
      if (cancel) {
        cancel();
        agentReadyCancels.current.delete(s.id);
      }
    }
  }, [sessions]);

  // Grupo de conexões é um grupo de SSH: o "+" abre outra sessão no mesmo host,
  // em vez de perguntar por uma pasta da máquina local.
  const groupSshHostId = useCallback(
    (group: string): string | null => {
      for (const w of layout.workspaces) {
        if (w.group !== group) continue;
        const hostId = workspaceSshHostId(w);
        if (hostId) return hostId;
      }
      return null;
    },
    [layout.workspaces, workspaceSshHostId],
  );

  const newSessionInGroup = useCallback(
    (group: string) => {
      // Grupo de conexões: o "+" pergunta qual host — o SSH abrange todas as
      // conexões, não só a última daquele grupo.
      if (groupSshHostId(group)) {
        setHostPickerOpen(true);
        return;
      }
      setPendingGroup(group);
      openNewSession();
    },
    [openNewSession, groupSshHostId],
  );

  const newTab = useCallback(async () => {
    if (!activeWorkspace) {
      openNewSession();
      return;
    }
    const hostId = workspaceSshHostId(activeWorkspace);
    // Aparelho do tailnet: a aba nova é outra sessão lá (o caminho do R2).
    const device = hostId ? null : workspaceTailnetHostId(activeWorkspace);
    if (device) {
      let session: Session;
      try {
        session = await remoteSessionCreate(device, 100, 30);
      } catch (e) {
        toastError(t("remoteOpenFailed"), translateError(e, t));
        return;
      }
      setSessions((prev) => applySessionFromCommand(prev, session));
      try {
        await createTab(session.id, activeWorkspace.id);
      } catch {
        void disposeSession(session.id).catch(() => {});
      }
      return;
    }
    const session = await createSession({
      kind: hostId ? { type: "ssh", host_id: hostId } : { type: "shell" },
      cwd: hostId ? undefined : (activeWorkspace.repo_root ?? undefined),
      cols: 100,
      rows: 30,
    });
    setSessions((prev) => upsertSession(prev, session));
    try {
      await createTab(session.id, activeWorkspace.id);
    } catch {
      void disposeSession(session.id).catch(() => {});
    }
  }, [activeWorkspace, openNewSession, workspaceSshHostId, workspaceTailnetHostId, t]);

  // Sessão aberta pelo core para um PR ("Abrir no TYBA"): se já existia e
  // está numa aba, só vai até ela; senão ganha uma aba no workspace ativo. Nos
  // dois casos a tela de Git fecha, para o shell do PR aparecer. Falha ao criar
  // a aba sobe para quem chamou (o detalhe do PR mostra o erro); a sessão só é
  // descartada se acabou de nascer.
  const adoptOpenedSession = useCallback(
    async (opened: Session) => {
      if (!activeWorkspace) return;
      const known = sessionById.has(opened.id);
      if (known && findSessionLocation(layout.workspaces, opened.id)) {
        goToSession(opened.id);
      } else {
        if (!known) setSessions((prev) => upsertSession(prev, opened));
        try {
          await createTab(opened.id, activeWorkspace.id);
        } catch (e) {
          if (!known) void disposeSession(opened.id).catch(() => {});
          throw e;
        }
      }
      void closeSideView(activeWorkspace.id).catch(() => {});
    },
    [activeWorkspace, sessionById, goToSession, layout.workspaces],
  );

  // Handoff entre agentes (H3): a sessão nova ganha aba logo depois da de
  // origem e fica ativa (o `create_tab` já ativa). Falha ao criar a aba
  // descarta a sessão recém-nascida e sobe para a folha mostrar o erro.
  const adoptHandoffSession = useCallback(
    async (opened: Session, origin: SessionId) => {
      const location = findSessionLocation(layout.workspaces, origin);
      setSessions((prev) => upsertSession(prev, opened));
      let tab: TabId;
      try {
        tab = await createTab(opened.id, location?.workspaceId);
      } catch (e) {
        void disposeSession(opened.id).catch(() => {});
        throw e;
      }
      const w = layout.workspaces.find((ws) => ws.id === location?.workspaceId);
      const at = w ? w.tabs.findIndex((x) => x.id === location?.tabId) : -1;
      if (at >= 0) void moveTab(tab, at + 1).catch(() => {});
    },
    [layout.workspaces],
  );

  const runInTerminal = useCallback(
    async (command: string) => {
      if (!activeWorkspace) {
        openNewSession();
        return;
      }
      const session = await createSession({
        kind: { type: "shell" },
        cwd: activeWorkspace.repo_root ?? undefined,
        cols: 100,
        rows: 30,
      });
      setSessions((prev) => upsertSession(prev, session));
      try {
        await createTab(session.id, activeWorkspace.id);
        window.setTimeout(() => {
          void writeToSession(session.id, `${command}\n`).catch(() => {});
        }, 400);
      } catch {
        void disposeSession(session.id).catch(() => {});
      }
    },
    [activeWorkspace, openNewSession],
  );

  const openProjectFolder = useCallback(async () => {
    const dir = await openFileDialog({ directory: true, multiple: false });
    if (typeof dir !== "string") return;
    void setPref("pref.last_session_dir", dir).catch(() => {});
    await newSession(dir, basename(dir));
  }, [newSession]);

  // "Abrir sessão" da tela inicial: cada combinação pela intenção que já
  // existe — shell como o "Abrir pasta", agente na pasta como o review
  // (`attach_existing`, sem worktree), host pelo `connect_host`.
  const launchFromEmpty = useCallback(
    (plan: LaunchPlan) => {
      // O ⌘⏎ da tela inicial escuta a janela inteira, mesmo coberta.
      if (launchBlocks("newSession")) return;
      const run = async () => {
        if (plan.kind === "ssh") return connectToHost(plan.host);
        if (plan.cwd) void setPref("pref.last_session_dir", plan.cwd).catch(() => {});
        if (plan.kind === "shell") {
          return newSession(plan.cwd, plan.cwd ? basename(plan.cwd) : "shell");
        }
        const cwd = plan.cwd ?? (await homeDir());
        await spawnAgentSession(dirLabel(cwd), cwd, plan.runner);
      };
      void run().catch((e) => toastError(t("startFailed"), e));
    },
    [connectToHost, newSession, spawnAgentSession, launchBlocks, t],
  );

  const confirmCloseWithRunningAgent = useCallback(
    async (running: Session | null): Promise<boolean> => {
      if (!running) return true;
      const proceed = await requestConfirm({
        title: t("closeAgentRunningTitle"),
        detail: t("closeAgentRunningDetail", { title: running.title }),
        confirmLabel: t("closeAnyway"),
        cancelLabel: t("showRunning"),
        destructive: true,
      });
      if (!proceed) goToSession(running.id);
      return proceed;
    },
    [t, goToSession],
  );

  const killWorkspace = useCallback(
    async (id: string) => {
      const ws = layout.workspaces.find((w) => w.id === id);
      const running = ws ? workspaceRunningAgent(ws, sessionById) : null;
      if (!(await confirmCloseWithRunningAgent(running))) return;
      // Decisão 5: uma aba de host com outro TYBA nela confirma uma vez.
      const bound = ws?.tabs.flatMap((tab) => (tab.root ? leafSessions(tab.root) : [])) ?? [];
      if (!(await confirmCloseRemote(bound))) return;
      // O core recusa fechar sessão aberta em outro TYBA: a recusa vira aviso.
      try {
        await closeWorkspace(id);
      } catch (e) {
        toastError(t("closeFailed"), translateError(e, t));
        return;
      }
      await refreshSessions();
    },
    [layout.workspaces, sessionById, confirmCloseWithRunningAgent, confirmCloseRemote, refreshSessions, t],
  );

  /** Editores com alteração não salva que fechar esta aba levaria junto: o
   *  próprio editor, ou os editores das sessões do terminal que fecha. */
  const confirmCloseDirtyEditors = useCallback(
    async (tab: Tab): Promise<boolean> => {
      const views = tab.root
        ? dirtyEditorsOf(leafSessions(tab.root))
        : isEditorDirty(tab.view)
          ? [tab.view as string]
          : [];
      if (views.length === 0) return true;
      const parsed = parseContentView(views[0]);
      const name = parsed?.kind === "editor" ? baseName(parsed.rel) : "";
      const ok = await requestConfirm({
        title: t("editorUnsavedTitle", { name }),
        detail: t("editorUnsavedDetail"),
        confirmLabel: t("editorUnsavedConfirm"),
        destructive: true,
      });
      if (ok) for (const view of views) setEditorDirty(view, false);
      return ok;
    },
    [t],
  );

  // ⌘W sem nada para fechar, ou com o Orbit na frente (a grade fica
  // escondida embaixo), fecha a janela. O pedido passa pelo core como o X:
  // é ele quem pergunta "Mover / Encerrar" ou esconde a `main`. O agente de
  // um nó do Orbit não está no layout: o core não sabe dele, a pergunta é
  // daqui.
  const closeThisWindow = useCallback(async (orbit = false) => {
    const win = getCurrentWindow();
    const node = orbit
      ? (sessions.find(
          (s) => isRunningAgent(s) && !findSessionLocation(layout.workspaces, s.id),
        ) ?? null)
      : null;
    const running =
      node ??
      ownWorkspaces
        .map((w) => workspaceRunningAgent(w, sessionById))
        .find((s) => s !== null) ??
      null;
    if (running) {
      const plan = node ? null : await closeWindowPlan(win.label).catch(() => null);
      if (
        windowCloseConfirms(running, plan, windowView?.separate ?? false) &&
        !(await requestConfirm({
          title: t("windowCloseRunningTitle"),
          detail: t("windowCloseRunningDetail", { title: running.title }),
          confirmLabel: t("windowCloseRunningConfirm"),
          destructive: true,
        }))
      ) {
        return;
      }
    }
    await win.close().catch((error) => toastError(t("windowCloseFailed"), error));
  }, [t, sessions, layout.workspaces, ownWorkspaces, sessionById, windowView?.separate]);

  const closeActivePane = useCallback(async () => {
    // Tela cheia aberta: o pane fica escondido por baixo e não é o alvo.
    const screen = screenOf(sideView);
    if (screen && activeWorkspace) {
      const file =
        screen.kind === "files" ? activeFile(activeWorkspace.screens.files, screen.session) : null;
      if (closeTarget(screen.kind, file) === "file" && file) {
        await closeScreenFile(activeWorkspace.id, file);
      } else {
        await closeSideView(activeWorkspace.id).catch(() => {});
      }
      return;
    }
    if (!activeTab) {
      await closeThisWindow();
      return;
    }
    if (!activeTab.active_pane && !(await confirmCloseDirtyEditors(activeTab))) return;
    if (activeTab.active_pane) {
      const running = activeTab.root
        ? paneRunningAgent(activeTab.root, activeTab.active_pane, sessionById)
        : null;
      if (!(await confirmCloseWithRunningAgent(running))) return;
      const paneSid = activeTab.root
        ? paneSession(activeTab.root, activeTab.active_pane)
        : null;
      if (paneSid && !(await confirmCloseRemote([paneSid]))) return;
      try {
        await closePaneAnimated(activeTab.active_pane);
      } catch (e) {
        toastError(t("closeFailed"), translateError(e, t));
        return;
      }
    } else {
      const running = tabRunningAgent(activeTab, sessionById);
      if (!(await confirmCloseWithRunningAgent(running))) return;
      if (activeTab.root && !(await confirmCloseRemote(leafSessions(activeTab.root)))) return;
      try {
        await closeTab(activeTab.id);
      } catch (e) {
        toastError(t("closeFailed"), translateError(e, t));
        return;
      }
    }
    await refreshSessions();
  }, [
    t,
    sideView,
    activeWorkspace,
    activeTab,
    sessionById,
    confirmCloseWithRunningAgent,
    confirmCloseDirtyEditors,
    confirmCloseRemote,
    refreshSessions,
    closePaneAnimated,
    closeThisWindow,
  ]);

  const closeTabAndRefresh = useCallback(
    async (id: string) => {
      const tab = layout.workspaces
        .flatMap((w) => w.tabs)
        .find((tt) => tt.id === id);
      const running = tab ? tabRunningAgent(tab, sessionById) : null;
      if (!(await confirmCloseWithRunningAgent(running))) return;
      if (tab && !(await confirmCloseDirtyEditors(tab))) return;
      if (tab?.root && !(await confirmCloseRemote(leafSessions(tab.root)))) return;
      try {
        await closeTab(id);
      } catch (e) {
        toastError(t("closeFailed"), translateError(e, t));
        return;
      }
      await refreshSessions();
    },
    [
      t,
      layout.workspaces,
      sessionById,
      confirmCloseWithRunningAgent,
      confirmCloseDirtyEditors,
      confirmCloseRemote,
      refreshSessions,
    ],
  );

  const toggleSettings = useCallback(() => {
    if (activeTab?.view === "settings") {
      void closeTabAndRefresh(activeTab.id);
    } else {
      void openViewTab("settings").catch(() => {});
    }
  }, [activeTab, closeTabAndRefresh]);

  // Fechar pelo ✕/Esc toca a saída antes de a aba sumir.
  const closeSettingsAnimated = useCallback(() => {
    // Configurações atrás do editor de launch config: o Esc é dele.
    if (launchEditing) return;
    if (reducedMotion) {
      toggleSettings();
      return;
    }
    setSettingsExiting(true);
    window.setTimeout(() => {
      setSettingsExiting(false);
      toggleSettings();
    }, 260);
  }, [launchEditing, reducedMotion, toggleSettings]);


  const changeDetailsPref = useCallback((value: DetailsPref) => {
    setDetailsPref(value);
    void setPref(DETAILS_PREF_KEY, value).catch(() => {});
  }, []);

  const toggleWorkspaceDetails = useCallback(
    (id: string) => {
      setDetailOverrides((prev) => {
        const globalOn = detailsPref === "on";
        const current = prev[id] ?? detailsPref;
        const next = { ...prev, [id]: current === "on" ? "off" : ("on" as DetailsPref) };
        if ((next[id] === "on") === globalOn) delete next[id];
        void setPref(DETAILS_OVERRIDES_KEY, JSON.stringify(next)).catch(
          () => {},
        );
        return next;
      });
    },
    [detailsPref],
  );

  const changeAccountName = useCallback((value: string) => {
    setAccountName(value);
    void setPref(ACCOUNT_NAME_KEY, value).catch(() => {});
  }, []);

  const changeBindings = useCallback((value: Bindings) => {
    setBindings(value);
    void setPref(BINDINGS_PREF_KEY, JSON.stringify(bindingOverrides(value))).catch(
      () => {},
    );
  }, []);

  const changeShowContainers = useCallback((value: boolean) => {
    setShowContainers(value);
    void setPref(SHOW_CONTAINERS_KEY, value ? "on" : "off").catch(() => {});
  }, []);

  const changeShowGitStatus = useCallback((value: boolean) => {
    setShowGitStatus(value);
    void setPref(GIT_STATUS_KEY, value ? "on" : "off").catch(() => {});
  }, []);

  const changeWorktreeDefault = useCallback((value: boolean) => {
    setWorktreeDefault(value);
    void setPref(WORKTREE_DEFAULT_KEY, value ? "on" : "off").catch(() => {});
  }, []);

  const changeFocusHud = useCallback((value: boolean) => {
    setFocusHud(value);
    void setPref(FOCUS_HUD_KEY, value ? "on" : "off").catch(() => {});
  }, []);

  const changeToolbarPref = useCallback((next: ToolbarPref) => {
    setToolbarPref(next);
    void setPref(TOOLBAR_PREF_KEY, JSON.stringify(next)).catch(() => {});
  }, []);

  const changeRichInputPref = useCallback(
    async (next: RichInputPref) => {
      if (next.agentRegex !== richInputPref.agentRegex) {
        const accepted = await setAgentMatchPattern(next.agentRegex).catch(
          () => false,
        );
        if (!accepted) {
          setRichInputRegexInvalid(true);
          return;
        }
      }
      setRichInputRegexInvalid(false);
      setRichInputPref(next);
      void setPref(RICH_INPUT_PREF_KEY, JSON.stringify(next)).catch(() => {});
    },
    [richInputPref.agentRegex],
  );

  const changeEditor = useCallback((value: string) => {
    setEditorPref(value);
    void setPref(EDITOR_PREF_KEY, value).catch(() => {});
  }, []);

  const changeReviewAgent = useCallback((value: string) => {
    setReviewAgent(value);
    void setPref(REVIEW_AGENT_KEY, value).catch(() => {});
  }, []);

  const changeShellIntegration = useCallback((value: boolean) => {
    setShellIntegration(value);
    void setPref(SHELL_INTEGRATION_KEY, value ? "on" : "off").catch(() => {});
  }, []);

  // Vale no próximo boot: quem lê a pref é o core, no startup.
  const changeStartup = useCallback((value: StartupMode) => {
    setStartup(value);
    void setPref(STARTUP_KEY, value).catch(() => {});
  }, []);

  // ⌘B só mostra ou esconde a barra inteira (dono, 2026-11-19: o modo "só
  // ícones" não precisa existir).
  const toggleSidebar = useCallback(() => {
    setSidebar((current) => (current === "open" ? "hidden" : "open"));
  }, []);

  useEffect(() => {
    requestTerminalRelayout();
  }, [sidebar]);

  // Alça da borda direita da barra, no molde do `startSideDrag`: limitada a
  // [220, 400]; abaixo de 160 oculta (como o ⌘B) e a largura guardada fica a
  // última válida. Relayout do terminal e gravação da pref só no fim.
  const sidebarWidthRef = useRef(sidebarWidth);
  sidebarWidthRef.current = sidebarWidth;
  const startSidebarDrag = useCallback((e: React.PointerEvent) => {
    e.preventDefault();
    const aside = (e.currentTarget as HTMLElement).previousElementSibling;
    if (!aside) return;
    const left = aside.getBoundingClientRect().left;
    const apply = (ev: PointerEvent) => {
      const w = sidebarDragWidth(ev.clientX - left);
      if (w === null) {
        setSidebar("hidden");
        return;
      }
      setSidebar("open");
      setSidebarWidth(w);
    };
    const up = (ev: PointerEvent) => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      apply(ev);
      requestTerminalRelayout();
      void setPref(
        SIDEBAR_WIDTH_KEY,
        String(sidebarDragWidth(ev.clientX - left) ?? sidebarWidthRef.current),
      ).catch(() => {});
    };
    function move(ev: PointerEvent) {
      if (ev.buttons === 0) {
        up(ev);
        return;
      }
      apply(ev);
    }
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  }, []);
  const resetSidebarWidth = useCallback(() => {
    setSidebarWidth(SIDEBAR_DEFAULT_WIDTH);
    requestTerminalRelayout();
    void setPref(SIDEBAR_WIDTH_KEY, String(SIDEBAR_DEFAULT_WIDTH)).catch(() => {});
  }, []);

  // ⌘B com movimento (dono, 2026-11-22), por FLIP como os painéis: a área
  // principal vai direto à largura nova e só desliza do lugar antigo; a
  // barra entra com fade (`.tyba-sidebar-in`). `offsetLeft` não enxerga o
  // `transform`, então um ⌘B no meio do deslize mede o lugar certo.
  const mainLeft = useRef<number | null>(null);
  useLayoutEffect(() => {
    const el = mainAreaRef.current;
    if (!el) return;
    const left = el.offsetLeft;
    const old = mainLeft.current;
    mainLeft.current = left;
    if (old === null || old === left) return;
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    el.animate([{ transform: `translateX(${old - left}px)` }, { transform: "none" }], {
      duration: 280,
      easing: "cubic-bezier(0.16, 1, 0.3, 1)",
    });
  }, [sidebar]);

  useEffect(() => {
    if (!showContainers) return;
    let cancelled = false;
    const check = async () => {
      try {
        const ok = await dockerAvailable();
        if (cancelled) return;
        setDockerUp(ok);
        if (!ok) {
          setDockerRunning(0);
          return;
        }
        const list = await dockerListContainers(null, true);
        if (!cancelled) {
          setDockerRunning(list.filter((c) => c.state === "running").length);
        }
      } catch {
        if (!cancelled) {
          setDockerUp(false);
          setDockerRunning(0);
        }
      }
    };
    void check();
    const timer = window.setInterval(() => void check(), 30_000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [showContainers]);

  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    void (async () => {
      const un = await onLayoutChanged((state) => {
        if (cancelled) return;
        const lost = layoutLostSession(layoutRef.current.workspaces, state.workspaces);
        setLayout(state);
        const known = sessionIdsRef.current;
        const hasUnknownSession = state.workspaces.some((w) =>
          w.tabs.some(
            (tab) =>
              tab.root !== null &&
              leafSessions(tab.root).some((id) => !known.has(id)),
          ),
        );
        if (hasUnknownSession || lost) void refreshSessions();
      });
      if (cancelled) {
        un();
        return;
      }
      unlisten = un;
      // UMA chamada, e não dezoito.
      //
      // Eram 18 `invoke` no mount, 16 deles `get_pref`. Comando síncrono do
      // Tauri roda na main thread do macOS — a mesma que desenha o webview —,
      // então "paralelo" no JS vira fila ali, entremeada com a construção dos
      // terminais. O core devolve prefs, sessões e layout de uma vez.
      const snapshot = await bootSnapshot().catch(() => null);
      if (cancelled) return;
      // A falha do boot precisa ser lida AQUI também, e não só no poll.
      //
      // O poll só roda enquanto `bootReady` é falso. Quando a thread de boot
      // morre, o core abre o portão assim mesmo — senão todo comando de escrita
      // pagaria o timeout —, então este snapshot volta `ready: true` COM
      // `bootFailure`. Ler só no poll significa que `markReady()` desmonta o
      // efeito e cancela o timer antes do primeiro tick, e o aviso nunca sai:
      // um app sem sessão, sem layout e sem explicação, que é exatamente o
      // "vazio indistinguível de falha" que este campo existe para evitar.
      if (snapshot?.bootFailure) reportBootFailure(snapshot.bootFailure);
      // Só aplica se veio de fato: `{}` de uma chamada que rejeitou não é
      // "nenhuma preferência", é "não sei" — e gravar isso como estado deixaria
      // o dono com todos os padrões pela vida da janela. O poll reaplica.
      if (snapshot) applyPrefs(snapshot.prefs);
      // As listas passam pela thread de boot e só valem quando ela terminou —
      // vazio do meio do boot não é vazio. Ver `mergeLoaded`.
      const loaded = acceptLoaded(
        snapshot ? { ready: snapshot.ready, value: snapshot } : null,
      );
      if (loaded) {
        setSessions(loaded.sessions);
        setLayout(loaded.layout);
      }
      // Só o layout que valeu como estado decide o modal. Resposta atrasada não
      // decide nada: quem decidiu foi o handler do `app://ready`, com o layout
      // que ele mesmo reconsultou.
      promptNewSessionIfEmpty(
        loaded !== null,
        loaded?.layout.workspaces.length ?? 0,
      );
    })();
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [acceptLoaded, refreshSessions, promptNewSessionIfEmpty, applyPrefs]);

  // Texto que a linha do TYBA recebeu de fora — paste, histórico, snippet.
  // Declarado aqui, e não junto do resto da linha lá embaixo, porque o
  // `deliverPaste` precisa dele.
  //
  // Por SESSÃO: cada painel tem a própria linha, e o texto vai para a linha do
  // painel a que foi endereçado — nunca para "a linha", que com a tela dividida
  // seria a do painel que por acaso tem o foco.
  const [injected, setInjected] = useState<
    Record<string, { text: string; nonce: number; insert?: boolean }>
  >({});
  const injectLine = useCallback(
    (sessionId: SessionId, text: string, insert?: boolean) => {
      setInjected((prev) => ({
        ...prev,
        [sessionId]: { text, nonce: Date.now(), insert },
      }));
    },
    [],
  );
  // Qual linha está no comando do teclado, por sessão. Ref pelo mesmo motivo
  // que `promptModesRef` existe: as linhas só são calculadas bem abaixo, e uma
  // dependência de `useCallback` seria lida antes de existir.
  const ownsLineRef = useRef<Record<string, boolean>>({});

  // `insert`: na linha do TYBA o texto entra no cursor em vez de trocar a
  // linha (arquivo solto no painel).
  const deliverPaste = useCallback(
    (sessionId: SessionId, raw: string, insert?: boolean) => {
      const entry = getTerm(sessionId);
      if (!entry) return;
      // A dona do teclado é a linha DESTA sessão. Colar num painel vizinho vai
      // para o que é dono do teclado lá — a linha dele ou o terminal dele.
      const route = routePaste({
        raw,
        ownsCommandLine: ownsLineRef.current[sessionId] ?? false,
        bracketed: entry.term.modes.bracketedPasteMode,
      });
      if (!route) return;
      if (route.to === "line") {
        injectLine(sessionId, route.text, insert);
        return;
      }
      if (route.to === "terminal") {
        entry.term.paste(route.text);
        return;
      }
      setPastePrompt({ sessionId, text: route.text });
    },
    [injectLine],
  );

  const pasteFromClipboard = useCallback(async () => {
    if (!activeId) return;
    // O alvo é decidido ANTES de esperar a área de transferência: o foco pode
    // trocar de painel enquanto ela responde.
    const target = activeId;
    let paste: ClipboardDelivery | null = null;
    try {
      paste = await readClipboardPaste();
    } catch {
      return;
    }
    if (paste) deliverPaste(target, paste.text, paste.insert);
  }, [activeId, deliverPaste]);

  const confirmPaste = useCallback(
    (mode: "raw" | "single") => {
      if (!pastePrompt) return;
      const entry = getTerm(pastePrompt.sessionId);
      const text =
        mode === "single"
          ? flattenPaste(pastePrompt.text)
          : sanitizePaste(pastePrompt.text);
      // O comando pode ter terminado entre abrir o preview e confirmar, e aí a
      // linha do TYBA voltou a ser a dona do teclado: o `term.paste` seria
      // engolido e o texto confirmado sumiria sem aviso.
      if (ownsLineRef.current[pastePrompt.sessionId]) {
        injectLine(pastePrompt.sessionId, text);
        setPastePrompt(null);
        return;
      }
      entry?.term.paste(text);
      entry?.term.focus();
      setPastePrompt(null);
    },
    [pastePrompt, injectLine],
  );

  // O Orbit aberto (declarado mais abaixo): o ⌘⇧G vai para o compositor.
  const orbitOpenRef = useRef(false);
  // Devolve `true` quando o editor de launch config ficou com o caminho: agiu
  // no rascunho, ou em nada, nunca na grade que não se vê.
  const toLaunchEditor = useCallback(
    (path: LaunchEditorPath, tabIndex?: number): boolean => {
      if (!launchEditing) return false;
      const route = launchEditorRoute(path);
      // O Orbit aberto cobre também o editor: aí o rascunho não se vê.
      if (route.to === "draft" && !orbitOpenRef.current) {
        launchActionRef.current?.(route.action, tabIndex);
      }
      return route.to !== "app";
    },
    [launchEditing],
  );
  // Despacho único das ações: o teclado e o menu nativo do macOS entram por
  // aqui. Duas cópias desta lista divergiriam no primeiro atalho novo.
  const runAction = useCallback(
    (action: KeyAction) => {
      // ⇧+seta num campo do editor é seleção de texto, não troca de aba — pelo
      // menu nativo o acelerador chega aqui sem passar pelo keydown.
      if (launchEditing && inLaunchEditorField() && isTextSelectionCombo(bindings[action])) {
        return;
      }
      if (toLaunchEditor(action)) return;
      if (action === "paletteActions") {
        openPalette("actions");
      } else if (action === "paletteSessions") {
        openPalette("sessions");
      } else if (action === "paletteHistory") {
        openPalette("history");
      } else if (action === "paletteSnippets") {
        openPalette("snippets");
      } else if (action === "panel") {
        toggleSidebar();
      } else if (action === "files") {
        if (fileSessionId) void openFilesPanel(fileSessionId).catch(() => {});
      } else if (action === "clear") {
        // Manda `clear` para o shell em vez de limpar por conta própria: esse
        // caminho já existe e já leva os BLOCOS junto (`Action::Wipe`), que em
        // modo bloco é o que "limpar" significa. Um segundo mecanismo aqui
        // divergiria do primeiro no dia em que um dos dois mudasse.
        //
        // Com comando em execução não faz nada: `clear` ali não limparia
        // coisa alguma, viraria texto na entrada do programa em voo — e o
        // `y` que o usuário não digitou é exatamente o tipo de acidente que a
        // regra dos três estados existe para evitar.
        const alvo = activeId;
        if (alvo && !sessionCommandsRef.current[alvo]?.running) {
          void writeToSession(alvo, "clear\n").catch(() => {});
        }
      } else if (action === "filesFinder") {
        openPalette("files");
      } else if (action === "newTab") {
        void newTab();
      } else if (action === "closePane") {
        if (!orbitOpenRef.current) {
          void closeActivePane();
        } else if (!guardDesignExit(() => void closeThisWindow(true))) {
          // Marcas no Design Mode: o guarda pergunta antes, como ao sair do Orbit.
          void closeThisWindow(true);
        }
      } else if (action === "openFolder") {
        void openProjectFolder();
      } else if (action === "toggleOrbit") {
        // Indo para o Orbit, o terminal de baixo não fica com o foco: as
        // teclas cairiam num xterm escondido.
        (document.activeElement as HTMLElement | null)?.blur();
        setMachineScreen(null);
        setOrbitOpen((o) => !o);
      } else if (action === "newSession") {
        openNewSession();
      } else if (action === "newWorktreeSession") {
        openNewSession(true);
      } else if (action === "newWindow") {
        void newWindow().catch(() => {});
      } else if (action === "prevSession") {
        cycleWorkspace(-1);
      } else if (action === "nextSession") {
        cycleWorkspace(1);
      } else if (action === "nextAttentionSession") {
        void toggleAgentQueue().catch(() => {});
      } else if (action === "prevTab") {
        cycleTab(-1);
      } else if (action === "nextTab") {
        cycleTab(1);
      } else if (action === "tabBack") {
        void backTab().catch(() => {});
      } else if (action === "paneLeft") {
        focusPaneInDirection("left");
      } else if (action === "paneRight") {
        focusPaneInDirection("right");
      } else if (action === "paneUp") {
        focusPaneInDirection("up");
      } else if (action === "paneDown") {
        focusPaneInDirection("down");
      } else if (action === "paneZoom") {
        if (activeTab?.active_pane) toggleZoomOf(activeTab.active_pane);
      } else if (action === "paneSwapLeft") {
        swapActiveWith("left");
      } else if (action === "paneSwapRight") {
        swapActiveWith("right");
      } else if (action === "paneSwapUp") {
        swapActiveWith("up");
      } else if (action === "paneSwapDown") {
        swapActiveWith("down");
      } else if (action === "paneBack") {
        void focusBack().catch(() => {});
      } else if (action === "settings") {
        toggleSettings();
      } else if (action === "splitRight") {
        void splitActive("v");
      } else if (action === "splitDown" && orbitOpenRef.current) {
        // No Orbit o ⌘⇧D é o Design Mode do navegador (B7); no Terminal, dividir.
        window.dispatchEvent(new Event(ORBIT_DESIGN_EVENT));
      } else if (action === "splitDown") {
        void splitActive("h");
      } else if (action === "nextPane") {
        cyclePane();
      } else if (action === "search") {
        // Só o menu chega aqui: pelo teclado o ⌘F passa pelo caminho de cima,
        // que exige o terminal em foco.
        if (getTerm(activeId)) setSearchOpen((v) => !v);
      } else if (action === "promptLine" && activeId) {
        // Alterna na sessão VIVA: a preferência só entra por env no spawn, e
        // pedir sessão nova para experimentar é atrito demais.
        void togglePromptMode(activeId).catch(() => {});
      } else if (action === "richInput" && orbitOpenRef.current) {
        // No Orbit o ⌘⇧G é do compositor (B2); no Terminal, do Rich Input.
        window.dispatchEvent(new Event(ORBIT_COMPOSE_EVENT));
      } else if (action === "richInput" && activeId) {
        if (richInputFocused.current) {
          richInputFocused.current = false;
          getTerm(activeId)?.term.focus();
        } else {
          openRichInput(activeId);
        }
      }
    },
    [
      launchEditing,
      toLaunchEditor,
      bindings,
      activeId,
      fileSessionId,
      openPalette,
      toggleSidebar,
      newTab,
      closeActivePane,
      closeThisWindow,
      openProjectFolder,
      newWindow,
      cycleWorkspace,
      cycleTab,
      focusPaneInDirection,
      activeTab,
      toggleZoomOf,
      swapActiveWith,
      toggleSettings,
      splitActive,
      cyclePane,
      openRichInput,
    ],
  );

  // Quem é dono do teclado agora. A regra vive em lib/commandLine.ts, testada:
  // é ela que impede a caixa de engolir a senha que o sudo está pedindo.
  //
  // Por PAINEL: cada sessão com painel tem a própria linha, e o estado dela —
  // visível, editável, dona do teclado — sai só do estado DAQUELA sessão. O
  // vizinho do `vim` continua no prompt; o vizinho de um comando rodando
  // continua aceitando texto. Ver `paneLine`.
  //
  // O shell só reporta o modo no primeiro prompt — depois de carregar rc,
  // framework e plugins. Até lá a linha aparece desabilitada em vez de a tela
  // ficar em branco sem lugar nenhum para digitar. A preferência só adianta a
  // linha onde o hook pode chegar (ver `lineVisible`).
  const paneLines = new Map<string, PaneLine>();
  for (const s of sessions) {
    if (!pannedSessions.has(s.id) && !orbitPanes[s.id]) continue;
    paneLines.set(
      s.id,
      paneLine({
        kind: s.kind,
        sessionIntegration: integrations[s.id],
        reported: promptModes[s.id],
        promptModePref,
        hookExpected: hookExpected[s.id],
        // A rajada é interceptada no xterm; a linha do TYBA o deixa
        // somente-leitura. Ver `OwnerInput.broadcasting`.
        broadcasting:
          broadcastOn &&
          s.kind.type === "ssh" &&
          broadcastSet.includes(s.id),
        altScreen: altScreens[s.id] ?? false,
        command: sessionCommands[s.id],
        agentRunning: detectedBySession.has(s.id),
      }),
    );
  }
  const ownsLines: Record<string, boolean> = {};
  for (const [id, line] of paneLines) ownsLines[id] = line.owns;
  ownsLineRef.current = ownsLines;
  // A sessão ativa ainda decide o que é da JANELA: a caixa de agente e o
  // histórico/snippet pedidos pela paleta.
  const ownsCommandLine = activeId ? (ownsLines[activeId] ?? false) : false;

  // Voltar do vim, o fim de um comando ou a troca de painel devolvem o foco à
  // linha — só à do painel ATIVO. Cada linha guarda o próprio contador; o
  // painel que terminou um comando sem estar em foco não rouba o teclado.
  const [lineFocusNonces, setLineFocusNonces] = useState<
    Record<string, number>
  >({});
  const focusLine = useCallback((id: SessionId) => {
    setLineFocusNonces((prev) => ({ ...prev, [id]: (prev[id] ?? 0) + 1 }));
  }, []);

  // Arquivo solto na janela (Finder, miniatura de captura do macOS): o Tauri
  // intercepta o drop e manda os caminhos; eles entram no painel sob o ponto
  // pelo mesmo caminho do paste — linha do TYBA se ela é dona do teclado,
  // senão o PTY. Fora de um painel (Configurações, telas cheias, Orbit) nada
  // acontece. Drag interno do webview (templates do Orbit) chega sem caminho
  // e é ignorado.
  const [dropTarget, setDropTarget] = useState<SessionId | null>(null);
  const fileDropRef = useRef({ deliverPaste, paneLayout });
  fileDropRef.current = { deliverPaste, paneLayout };
  useEffect(() => {
    const paneAt = (pos: { x: number; y: number }): SessionId | null => {
      const p = dropPointToCss(pos, {
        windows: IS_WINDOWS,
        devicePixelRatio: window.devicePixelRatio,
        zoom: uiScaleFactor(),
      });
      const boxes = Array.from(
        document.querySelectorAll<HTMLElement>("[data-pane-session]"),
        (el) => {
          const r = el.getBoundingClientRect();
          return {
            session: el.dataset.paneSession ?? "",
            left: r.left,
            top: r.top,
            width: r.width,
            height: r.height,
          };
        },
      );
      const hit = paneAtPoint(p, boxes);
      // Painel coberto (modal, tela cheia por cima) não recebe.
      const top = document
        .elementFromPoint(p.x, p.y)
        ?.closest<HTMLElement>("[data-pane-session]");
      return hit && top?.dataset.paneSession === hit ? hit : null;
    };
    let hasFiles = false;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    void getCurrentWebview()
      .onDragDropEvent(({ payload }) => {
        if (payload.type === "leave") {
          hasFiles = false;
          setDropTarget(null);
          return;
        }
        if (payload.type === "enter") hasFiles = payload.paths.length > 0;
        if (!hasFiles) return;
        const target = paneAt(payload.position);
        if (payload.type !== "drop") {
          setDropTarget(target);
          return;
        }
        hasFiles = false;
        setDropTarget(null);
        const text = dropText(payload.paths);
        if (!target || !text) return;
        const { deliverPaste, paneLayout } = fileDropRef.current;
        const pane = paneLayout?.panes.find((p) => p.session === target);
        if (pane) void focusPane(pane.pane).catch(() => {});
        deliverPaste(target, text, true);
        if (!ownsLineRef.current[target]) getTerm(target)?.term.focus();
      })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);
  const attachOrbitPane = useCallback((id: SessionId) => {
    setOrbitPanes((prev) => ({ ...prev, [id]: (prev[id] ?? 0) + 1 }));
    return () =>
      setOrbitPanes((prev) => {
        const next = { ...prev };
        if ((next[id] ?? 0) <= 1) delete next[id];
        else next[id] -= 1;
        return next;
      });
  }, []);
  // A sessão do nó não entra pela grade: o estado do painel (comando, modo
  // prompt, blocos…) sai das assinaturas por `sessions`, então ela entra na
  // lista pela leitura do core. Uma pergunta por sessão — a que já morreu e
  // saiu do core não vira laço.
  // Marcada só depois de uma leitura que deu certo; a que falha (ou volta
  // `ready: false`) tenta de novo algumas vezes (`loadWithRetry`).
  const askedOrbitPanes = useRef<Set<string>>(new Set());
  // A altura da linha do TYBA de cada nó, medida: a faixa "O claude está com
  // o teclado" ocupa a mesma (ver `renderPane`).
  const orbitLineHeights = useRef<Record<string, number>>({});
  const askingOrbitPanes = useRef<Set<string>>(new Set());
  useEffect(() => {
    const missing = Object.keys(orbitPanes).filter(
      (id) =>
        !sessionById.has(id) &&
        !askedOrbitPanes.current.has(id) &&
        !askingOrbitPanes.current.has(id),
    );
    if (missing.length === 0) return;
    for (const id of missing) askingOrbitPanes.current.add(id);
    void loadWithRetry(refreshSessions).then((ok) => {
      for (const id of missing) {
        askingOrbitPanes.current.delete(id);
        if (ok) askedOrbitPanes.current.add(id);
      }
    });
  }, [orbitPanes, sessionById, refreshSessions]);
  // Painel solto (nó fechado, fora da tela, modo foco): esquece a pergunta e
  // relê a lista do core. A sessão que fechou sai da lista do `App` com os
  // blocos dela; a que segue viva fica (ver `orbitPanesToPrune`).
  const prevOrbitPanes = useRef<string[]>([]);
  const detachedOrbitPanes = useRef<Set<string>>(new Set());
  useEffect(() => {
    const left = prevOrbitPanes.current.filter((id) => !orbitPanes[id]);
    prevOrbitPanes.current = Object.keys(orbitPanes);
    for (const id of Object.keys(orbitPanes)) detachedOrbitPanes.current.delete(id);
    if (left.length === 0) return;
    for (const id of left) {
      askedOrbitPanes.current.delete(id);
      detachedOrbitPanes.current.add(id);
    }
    void refreshSessions();
  }, [orbitPanes, refreshSessions]);
  useEffect(() => {
    const detached = detachedOrbitPanes.current;
    if (detached.size === 0) return;
    const drop = new Set(
      orbitPanesToPrune({
        detached,
        sessions: sessions.map((s) => ({
          id: s.id,
          finished: isFinishedStatus(s.status),
        })),
        attached: (id) => Boolean(orbitPanes[id]),
        inLayout: (id) => Boolean(findSessionLocation(layout.workspaces, id)),
      }),
    );
    // A que já saiu do core (o `refreshSessions` a tirou) só leva os blocos.
    for (const id of detached) if (!sessionById.has(id)) drop.add(id);
    // Fica em `detached` até voltar a um nó: se uma leitura do core a trouxer
    // de novo (fechada), sai de novo.
    if (drop.size === 0) return;
    setSessions((prev) =>
      prev.some((s) => drop.has(s.id)) ? prev.filter((s) => !drop.has(s.id)) : prev,
    );
    setBlocks((prev) => {
      if (![...drop].some((id) => id in prev)) return prev;
      const next = { ...prev };
      for (const id of drop) delete next[id];
      return next;
    });
  }, [sessions, sessionById, orbitPanes, layout.workspaces]);
  const focusOrbitInput = useCallback(
    (id: SessionId) => {
      if (ownsLineRef.current[id]) focusLine(id);
      else getTerm(id)?.term.focus();
    },
    [focusLine],
  );
  // Com a tela de Git aberta o teclado é dela (Esc, campos): nada de puxar o
  // foco de volta por baixo. Quando ela desmonta, o effect roda de novo e o
  // foco volta ao terminal.
  const gitScreenOpen =
    gitScreenSession !== null ||
    filesScreenSession !== null ||
    dockerScreenSession !== null ||
    servicesScreenSession !== null ||
    launchEditing;
  // O Orbit cobre a área inteira: o teclado é dele enquanto estiver aberto.
  const [orbitOpen, setOrbitOpenNow] = useState(false);
  orbitOpenRef.current = orbitOpen;
  // B7 (D2): fechar o Orbit com marcas no Design Mode pergunta antes; o
  // "Descartar" fecha.
  const setOrbitOpen = useCallback((next: boolean | ((open: boolean) => boolean)) => {
    const value = typeof next === "function" ? next(orbitOpenRef.current) : next;
    if (!value && orbitOpenRef.current && guardDesignExit(() => setOrbitOpenNow(false))) return;
    setOrbitOpenNow(value);
  }, []);
  // Serviços e portas / Túneis abertos pelo Orbit: a tela da máquina,
  // sem sessão, por cima do Orbit (lá não há sessão à vista).
  const [machineScreen, setMachineScreen] = useState<ServicesSection | null>(null);
  // "Ir para o terminal" de uma sessão de nó, pedido ao Orbit.
  const [orbitFocus, setOrbitFocus] = useState<FocusSessionRequest | null>(null);
  // "Ir para o terminal" de Serviços e portas, no Terminal ou no Workspace.
  // Sessão da grade: vai ao Terminal, na aba dela. Sessão de nó do Orbit
  // não está em layout nenhum: abre o Workspace e vai ao nó.
  const focusSessionOrNode = useCallback(
    (id: SessionId) => {
      if (findSessionLocation(layout.workspaces, id)) {
        if (launchRefuses("goToSession")) return;
        setOrbitOpen(false);
        goToSession(id);
        return;
      }
      // O terminal de baixo não fica com o foco (ver o botão Workspace).
      (document.activeElement as HTMLElement | null)?.blur();
      setOrbitOpen(true);
      setOrbitFocus((f) => ({ sessionId: id, nonce: (f?.nonce ?? 0) + 1 }));
    },
    [layout.workspaces, goToSession, launchRefuses],
  );
  // Clicou no aviso do sistema de um nó que espera você: vai ao nó (o core
  // decide se o foco da janela foi esse clique).
  useEffect(() => {
    const off = onFocusSession((id) => focusSessionOrNode(id as SessionId));
    return () => {
      void off.then((fn) => fn());
    };
  }, [focusSessionOrNode]);
  const machineTunnels = useMemo(() => sshTunnelTargets(sessions, sshHosts), [sessions, sshHosts]);
  useEffect(() => {
    if (!activeId || gitScreenOpen || orbitOpen) return;
    if (ownsCommandLine) {
      focusLine(activeId);
      return;
    }
    // Devolveu o teclado ao terminal (vim abriu, comando começou, modo
    // desligado): o foco vai junto, senão as teclas caem numa caixa que já não
    // é dona da linha.
    getTerm(activeId)?.term.focus();
  }, [ownsCommandLine, activeId, focusLine, gitScreenOpen, orbitOpen]);

  // Quem responde se o PS1 saiu da tela é o SHELL, não o app: o hook relata por
  // `633;P` a cada prompt. Assumir pela preferência mentiria quando o hook não
  // subiu (shell sem integração, subshell, container).
  useEffect(() => {
    const ids = sessions.map((s) => s.id);
    // Rascunho de sessão que não existe mais não volta a ser lido por ninguém,
    // e o mapa é `ref`: sem isto ele só cresce enquanto o app estiver aberto.
    const vivos = new Set<string>(ids);
    for (const id of Object.keys(drafts.current)) {
      if (!vivos.has(id)) delete drafts.current[id];
    }
    for (const id of Object.keys(pendings.current)) {
      if (!vivos.has(id)) delete pendings.current[id];
    }
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    for (const id of ids) {
      void onSessionPromptMode(id, (on) =>
        setPromptModes((prev) =>
          prev[id] === on ? prev : { ...prev, [id]: on },
        ),
      ).then((un) => {
        if (disposed) un();
        else unlisteners.push(un);
      });
      // Consulta além de assinar: se o primeiro prompt chegou antes deste
      // listener existir, o evento se perdeu e a linha nunca apareceria.
      void sessionPromptMode(id)
        .then((on) => {
          if (!disposed && on) {
            setPromptModes((prev) => (prev[id] ? prev : { ...prev, [id]: on }));
          }
        })
        .catch(() => {});
      // Ao contrário do modo prompt, esta resposta é definitiva no instante do
      // spawn: não muda depois, então basta perguntar uma vez.
      // Também definitivo no spawn: o shell e o rc não mudam depois.
      void sessionShellBoot(id)
        .then((boot) => {
          if (!disposed) {
            setShellBoots((prev) => (id in prev ? prev : { ...prev, [id]: boot }));
          }
        })
        .catch(() => {});
      void sessionHookExpected(id)
        .then((expected) => {
          if (!disposed) {
            setHookExpected((prev) =>
              prev[id] === expected ? prev : { ...prev, [id]: expected },
            );
          }
        })
        .catch(() => {});
    }
    return () => {
      disposed = true;
      unlisteners.forEach((un) => un());
    };
  }, [sessions]);

  // Histórico persistido + os que chegam agora. O bloco vem pronto do core: o
  // front não parseia saída, só desenha os spans.
  useEffect(() => {
    // A SSH Session integrada grava bloco pelo mesmo caminho do shell local
    // (regra 14) — é o mesmo `133;A/B/C/D`, vindo do servidor.
    // Sem id repetido: um listener a mais duplicaria cada bloco.
    const ids = new Set(
      sessions
        .filter((s) =>
          isIntegratedSession({ kind: s.kind, integration: integrations[s.id] }),
        )
        .map((s) => s.id),
    );
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    for (const id of ids) {
      void sessionBlocks(id)
        .then((loaded) => {
          if (disposed || loaded.length === 0) return;
          setBlocks((prev) => {
            const merged = mergeBlockHistory(prev[id] ?? [], loaded);
            return merged === prev[id] ? prev : { ...prev, [id]: merged };
          });
        })
        .catch(() => {});
      void onBlockFinalized(id, (block) => {
        setBlocks((prev) => ({ ...prev, [id]: [...(prev[id] ?? []), block] }));
        // Bloco novo tira de cena o convite do anterior; o dele, se houver,
        // chega logo depois.
        setSnippetInvites((prev) => {
          if (!prev[id]) return prev;
          const next = { ...prev };
          delete next[id];
          return next;
        });
      }).then((un) => {
        if (disposed) un();
        else unlisteners.push(un);
      });
      void onSnippetInvite(id, (invite) => {
        setSnippetInvites((prev) => ({ ...prev, [id]: invite }));
      }).then((un) => {
        if (disposed) un();
        else unlisteners.push(un);
      });
      void onBlocksCleared(id, () => {
        setBlocks((prev) => (prev[id]?.length ? { ...prev, [id]: [] } : prev));
        setBlockPick((prev) => (prev?.session === id ? null : prev));
      }).then((un) => {
        if (disposed) un();
        else unlisteners.push(un);
      });
    }
    return () => {
      disposed = true;
      unlisteners.forEach((un) => un());
    };
  }, [sessions, integrations]);

  // Blocos marcados para copiar de uma vez. Estado de tela, não de sessão: é
  // qual cartão está aceso, e morre com a janela.
  const [blockPick, setBlockPick] = useState<{
    session: SessionId;
    selection: BlockSelection;
  } | null>(null);

  const pickBlock = useCallback(
    (session: SessionId, id: number, event: React.MouseEvent) => {
      // Arrastar texto dentro de um bloco termina em clique. Marcar o cartão
      // aqui apagaria a seleção que a pessoa acabou de fazer.
      //
      // Menos com shift: shift-clique é COMO o navegador estende seleção de
      // texto, então o guarda veria sempre texto selecionado e o intervalo de
      // blocos nunca aconteceria. Aqui shift é do bloco — e a seleção de texto
      // que ele deixou para trás vai embora junto.
      const text = window.getSelection();
      if (event.shiftKey) text?.removeAllRanges();
      else if (text && !text.isCollapsed) return;
      const order = (blocksRef.current[session] ?? []).map(
        (block) => block.id,
      );
      setBlockPick((prev) => {
        const current = prev?.session === session ? prev.selection : null;
        const next = selectBlock(current, order, id, modeFor(event));
        return next ? { session, selection: next } : null;
      });
    },
    [],
  );

  // A sessão é amarrada FORA do JSX, senão a prop nasce com identidade nova a
  // cada render e derruba o `memo` do cartão de bloco. Ver `handlerCache`.
  const pickerFor = useMemo(() => handlerCache(pickBlock), [pickBlock]);
  const clearPick = useCallback(() => setBlockPick(null), []);

  const markedBlocks = useMemo(
    () => (blockPick ? new Set(blockPick.selection.ids) : null),
    [blockPick],
  );

  // A faixa ao vivo só abre para comando que dura. Ver `LIVE_DELAY_MS`.
  const [liveSlow, setLiveSlow] = useState<Record<string, boolean>>({});
  const liveTimers = useRef<Record<string, number>>({});
  useEffect(() => {
    const timers = liveTimers.current;
    for (const [id, cmd] of Object.entries(sessionCommands)) {
      if (cmd?.running) {
        if (timers[id] === undefined) {
          timers[id] = window.setTimeout(() => {
            delete timers[id];
            setLiveSlow((prev) => (prev[id] ? prev : { ...prev, [id]: true }));
          }, LIVE_DELAY_MS);
        }
        continue;
      }
      if (timers[id] !== undefined) {
        window.clearTimeout(timers[id]);
        delete timers[id];
      }
      setLiveSlow((prev) => (prev[id] ? { ...prev, [id]: false } : prev));
    }
  }, [sessionCommands]);
  useEffect(() => {
    const timers = liveTimers.current;
    return () => {
      for (const timer of Object.values(timers)) window.clearTimeout(timer);
    };
  }, []);

  /**
   * A faixa ao vivo está aberta para esta sessão?
   *
   * Uma resposta só, usada pelo recorte do terminal e pelo layout dos blocos:
   * quando as duas contas divergem, o terminal fica recortado sem a lista
   * saber, e vira uma tira no rodapé do painel.
   */
  const liveOf = useCallback(
    (id: SessionId) =>
      Boolean(liveSlow[id]) &&
      !wipesTheScreen(sessionCommands[id]?.command ?? null),
    [liveSlow, sessionCommands],
  );

  // Quanto da tela a saída de cada sessão está ocupando — recorta a faixa ao
  // vivo na altura dela para o cartão nascer onde a saída estava.
  const [liveUsed, setLiveUsed] = useState<Record<string, number>>({});
  // Altura medida do header do bloco em execução. A lista encurta desse tanto —
  // o header é desenhado sobre o fim dela. Ver `BlockList.bottomInset`.
  //
  // Por SESSÃO, não por janela: com a tela dividida os headers são medidos em
  // painéis de larguras diferentes, e um valor único deixa o último a medir
  // sobrescrever o outro. Ver `lib/perSession`.
  const [activeHeaderPx, setActiveHeaderPx] = useState<Record<string, number>>(
    {},
  );

  // O corpo dos blocos acompanha a fonte do TERMINAL: é a mesma saída, e ela
  // mudava de tamanho ao virar cartão porque o corpo estava preso em 13px.
  //
  // Esta é preferência do dono e vale para a janela inteira — ao contrário das
  // medidas abaixo, que saem do layout de cada painel.
  const [termFontSize, setTermFontSize] = useState(getDefaultFontSize);
  // Altura real de uma linha do terminal, medida por ele. Ver `onLineHeight`.
  // Por sessão pelo mesmo motivo do header.
  const [termLineHeight, setTermLineHeight] = useState<Record<string, number>>(
    {},
  );
  // Enquanto o terminal de uma sessão não mediu, a estimativa sai da fonte —
  // é o que evita o primeiro render posicionar os blocos com altura chutada.
  const [termLineFactor, setTermLineFactor] = useState(getDefaultLineHeight);
  const fallbackLineHeight = termFontSize * termLineFactor;
  const reportLineHeight = useCallback((id: SessionId, px: number) => {
    setTermLineHeight((prev) => withEntry(prev, id, px));
  }, []);
  // Largura de uma célula, medida — a estimativa de altura do bloco precisa
  // saber quantos caracteres cabem na linha, porque o corpo do cartão quebra.
  const [termCellWidth, setTermCellWidth] = useState<Record<string, number>>({});
  const fallbackCellWidth = termFontSize * TERMINAL_CELL_WIDTH;
  const reportCellWidth = useCallback((id: SessionId, px: number) => {
    setTermCellWidth((prev) => withEntry(prev, id, px));
  }, []);
  const reportHeaderPx = useCallback((id: SessionId, px: number) => {
    setActiveHeaderPx((prev) => withEntry(prev, id, px));
  }, []);
  useEffect(() => {
    const sync = () => setTermFontSize(getDefaultFontSize());
    sync();
    window.addEventListener(FONT_SIZE_EVENT, sync);
    return () => window.removeEventListener(FONT_SIZE_EVENT, sync);
  }, []);
  useEffect(() => {
    const sync = () => setTermLineFactor(getDefaultLineHeight());
    sync();
    window.addEventListener(LINE_HEIGHT_EVENT, sync);
    return () => window.removeEventListener(LINE_HEIGHT_EVENT, sync);
  }, []);

  // O tty entrega linhas ou teclas? Decide se a seta vai ao PTY ou morre no
  // caminho — ver `swallowsArrow`.
  //
  // Consultado em intervalo, e não uma vez por comando: o MESMO comando troca
  // de modo no meio. O `npm create` pergunta `Ok to proceed? (y)` em canônico e
  // vira raw ao abrir o menu; um valor lido no início mandaria a seta para o
  // lado errado da metade em diante.
  //
  // Só enquanto há comando rodando: fora disso a linha do TYBA já é dona do
  // teclado e a resposta não muda nada.
  const [lineEcho, setLineEcho] = useState<Record<string, boolean>>({});
  const runningIds = useMemo(
    () =>
      Object.entries(sessionCommands)
        .filter(([, cmd]) => cmd?.running)
        .map(([id]) => id)
        .sort()
        .join(","),
    [sessionCommands],
  );
  useEffect(() => {
    const ids = runningIds ? runningIds.split(",") : [];
    if (ids.length === 0) return;
    let alive = true;
    const poll = () => {
      for (const id of ids) {
        void sessionLineEcho(id)
          .then((on) => {
            if (!alive) return;
            setLineEcho((prev) => withEntry(prev, id, on));
          })
          .catch(() => {});
      }
    };
    poll();
    const timer = window.setInterval(poll, LINE_ECHO_POLL_MS);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [runningIds]);
  const reportLiveRows = useCallback(
    (id: SessionId, used: number, total: number, scrolled: boolean) => {
      const next = usedFraction(used, total, scrolled);
      setLiveUsed((prev) => withEntry(prev, id, next));
    },
    [],
  );
  const blockPickRef = useRef<typeof blockPick>(null);
  blockPickRef.current = blockPick;

  const historyScope = useMemo(
    () => ({
      cwd: activeCwdKey,
      repoRoot: activeSession?.repo_root ?? null,
      sessionId: activeSession?.id ?? null,
    }),
    [activeCwdKey, activeSession?.repo_root, activeSession?.id],
  );

  // Histórico e snippet entram na linha pelo MESMO caminho do paste: bracketed
  // paste detectado, control chars sanitizados e confirmação quando é multilinha.
  // Nada é executado — quem aperta Enter é o dono.
  //
  // Endereçado pela sessão que pediu, nunca por `activeId` lido depois: entre o
  // clique e a entrega o foco pode ter trocado de painel, e o texto iria parar
  // na linha errada.
  //
  // `useStableCallback` e não `useCallback`: isto desce como `onInject` para o
  // `SessionBlocks`, que é `memo`. As dependências naturais deste handler são
  // as que mais mudam no app — `ownsLines` a cada começo e fim de comando —,
  // então a lista daria identidade nova em toda fronteira de comando e
  // invalidaria a memoização de TODOS os painéis, inclusive os que nada tinham
  // a ver com o comando. Ver `lib/stableProps`.
  const injectInto = useStableCallback((sessionId: SessionId, text: string) => {
    if (!text) return;
    // Sem decidir de novo para onde o texto vai: quem decide é o
    // `deliverPaste`, e duas cópias da regra divergiriam — foi assim que o
    // "Colar" do menu de contexto ficou inerte enquanto histórico e snippet
    // funcionavam.
    deliverPaste(sessionId, text);
    if (!ownsLineRef.current[sessionId]) getTerm(sessionId)?.term.focus();
  });
  // A paleta de histórico é da janela: o alvo é o painel ativo no momento da
  // escolha.
  const injectIntoActive = useStableCallback((text: string) => {
    if (activeId) injectInto(activeId, text);
  });

  const activeRepoRoot = activeSession?.repo_root ?? null;
  const pickSnippet = useCallback(
    (snippet: Snippet) => {
      // O alvo é o painel ativo NA ESCOLHA. Os placeholders e o render são
      // assíncronos, e o foco pode trocar de painel até o texto voltar.
      const target = activeId;
      if (!target) return;
      void snippetPlaceholders(snippet.command)
        .then((found) => {
          // Com segredo o snippet não vai para a linha: o token ficaria à
          // vista nela. O diálogo mascarado pede e o core roda (decisão 5).
          if (found.some((p) => p.secret)) {
            setSnippetAsk({
              ask: {
                snippetId: snippet.id,
                name: snippet.name,
                description: snippet.description,
                command: snippet.command,
                source: snippet.source,
                repo:
                  snippet.source === "repo"
                    ? (activeRepoRoot?.split(/[\\/]/).filter(Boolean).pop() ??
                      null)
                    : null,
                fields: found.map((p) => ({
                  name: p.name,
                  secret: p.secret,
                  value: p.secret ? "" : (p.default ?? ""),
                })),
              },
              sessionId: target,
              line: null,
            });
            return;
          }
          if (found.length === 0) {
            return renderSnippet(snippet.id, snippet.command, []).then(
              (text) => injectInto(target, text),
            );
          }
          setSnippetPrompt({ snippet, placeholders: found, sessionId: target });
        })
        .catch((error) => toastError(t("snippetsError"), error));
    },
    [activeId, activeRepoRoot, injectInto, t],
  );

  // Estáveis: entram em `SessionBlocks` e `CommandLine`, que são `memo`.
  const openSaveSnippet = useCallback(
    (sessionId: SessionId, command: string) =>
      setSaveSnippetFor({ command, sessionId }),
    [],
  );
  const closeSaveSnippet = useCallback(() => setSaveSnippetFor(null), []);
  const saveHistorySnippet = useStableCallback((command: string) =>
    setSaveSnippetFor({ command, sessionId: activeId ?? null }),
  );
  const dropSnippetInvite = useCallback((sessionId: SessionId) => {
    setSnippetInvites((prev) => {
      if (!prev[sessionId]) return prev;
      const next = { ...prev };
      delete next[sessionId];
      return next;
    });
  }, []);
  const answerSnippetInvite = useCallback(
    (sessionId: SessionId, action: SnippetInviteAction, command: string) => {
      if (action === "save") {
        setSaveSnippetFor({ command, sessionId });
        return;
      }
      if (action === "dismiss") {
        // Some só neste bloco: a próxima repetição convida de novo.
        dropSnippetInvite(sessionId);
        return;
      }
      void snippetInviteRefuse(command)
        .then(() => dropSnippetInvite(sessionId))
        .catch((error) => toastError(t("snippetSaveFailed"), error));
    },
    [dropSnippetInvite, t],
  );
  const askSnippetSecret = useCallback(
    (sessionId: SessionId, ask: SnippetAsk, line: string, done: () => void) =>
      setSnippetAsk({ ask, sessionId, line, done }),
    [],
  );

  const confirmSnippet = useCallback(
    (values: [string, string][]) => {
      const prompt = snippetPrompt;
      setSnippetPrompt(null);
      if (!prompt) return;
      void renderSnippet(prompt.snippet.id, prompt.snippet.command, values)
        .then((text) => injectInto(prompt.sessionId, text))
        .catch((error) => toastError(t("snippetsError"), error));
    },
    [snippetPrompt, injectInto, t],
  );

  const runMenuExtra = useCallback(
    (id: MenuExtraId) => {
      if (id === "menu:shortcuts") {
        setShortcutsOpen((open) => !open);
      } else if (id === "menu:checkUpdates") {
        // Abre as Configurações junto: sem versão nova o toast não aparece, e
        // um item de menu que não responde parece quebrado.
        void updateCheck().then(applyUpdate).catch(() => {});
        void openViewTab("settings").catch(() => {});
      } else if (id === "menu:docs") {
        void openExternalUrl(docsUrl(i18n.language)).catch(() => {});
      } else if (id === "menu:changelog") {
        void openExternalUrl(changelogUrl(i18n.language)).catch(() => {});
      } else if (id === "menu:issues") {
        void openExternalUrl(`${REPO_URL}/issues/new`).catch(() => {});
      } else if (id === "menu:services") {
        if (launchBlocks("openScreen")) return;
        if (fileSessionId) void openServicesPanel(fileSessionId).catch(() => {});
      } else if (id === "menu:renameWindow") {
        // O core manda o clique do menu à janela em foco: é esta.
        setRenamingWindow(true);
      }
    },
    [i18n.language, openViewTab, fileSessionId, applyUpdate, launchBlocks],
  );

  // O menu nativo espelha os atalhos e o idioma correntes: rebind e troca de
  // idioma remontam a barra.
  useEffect(() => {
    void setAppMenu(
      buildMenuSpec(t, bindings, { renameWindow: isSeparate(windowView) }),
    ).catch(() => {});
  }, [t, bindings, i18n.language, windowView?.separate, windowView?.name]);

  // O botão "Negar" do aviso do sistema segue o idioma do app.
  useEffect(() => {
    void setNotificationDenyLabel(t("notifyDenyAction")).catch(() => {});
  }, [t, i18n.language]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void onMenuAction((id) => {
      if (isMenuExtraId(id)) {
        runMenuExtra(id);
        return;
      }
      if (!(KEY_ACTIONS as string[]).includes(id)) return;
      // No macOS o acelerador do menu (⌘W, ⌘T…) chega por aqui, não pelo
      // keydown: com o Orbit aberto vale a mesma regra do teclado.
      if (orbitOpen && !allowedUnderOrbit(id as KeyAction)) return;
      runAction(id as KeyAction);
    }).then((un) => {
      if (disposed) un();
      else unlisten = un;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [runAction, runMenuExtra, orbitOpen]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (captureState.active) return;
      // Orbit aberto: o teclado é dele (o xterm do nó, os campos, o canvas).
      // Atalho do app que mexeria na grade escondida embaixo não age nem
      // consome a tecla.
      if (orbitOpen) {
        const combo = comboOf(e);
        const action = combo
          ? (Object.keys(bindings) as KeyAction[]).find((a) => bindings[a] === combo)
          : undefined;
        // Blocos marcados no nó Terminal: ⌘C copia e Esc limpa, como na grade.
        const pick = blockPickRef.current;
        const pickTerm = pick ? getTerm(pick.session) : undefined;
        const selection = window.getSelection();
        const pickKey = orbitPickKey({
          key: e.key,
          isCopy: action === "copy",
          pickSession: pick?.session ?? null,
          attached: (id) => Boolean(orbitPanesRef.current[id]),
          inTextField: inTextField(document.activeElement),
          textSelected:
            (selection !== null && !selection.isCollapsed) ||
            (isTermFocused(pickTerm) && (pickTerm?.term.hasSelection() ?? false)),
        });
        if (pick && pickKey) {
          e.preventDefault();
          e.stopPropagation();
          if (e.repeat) return;
          if (pickKey === "clear") {
            setBlockPick(null);
            return;
          }
          const chosen = pickedBlocks(pick.selection, blocksRef.current[pick.session] ?? []);
          if (chosen.length > 0) {
            void writeClipboardText(blocksMarkdown(chosen)).catch(() => {});
          }
          return;
        }
        if (!action || !allowedUnderOrbit(action)) return;
        e.preventDefault();
        e.stopPropagation();
        if (!e.repeat) runAction(action);
        return;
      }
      // Esc só sai da seleção de blocos quando o teclado não é de um campo:
      // com o foco na caixa de comando, Esc é dela — fecha a sugestão.
      if (
        e.key === "Escape" &&
        blockPickRef.current &&
        !inTextField(document.activeElement)
      ) {
        e.preventDefault();
        e.stopPropagation();
        setBlockPick(null);
        return;
      }
      // Voltar a digitar encerra o modo. Sem isto a seleção fica acesa por trás
      // de um comando novo, porque com o foco na caixa o Esc é dela — e o
      // usuário não tem como saber que precisa clicar em algum lugar.
      if (
        blockPickRef.current &&
        e.key.length === 1 &&
        !e.metaKey &&
        !e.ctrlKey &&
        !e.altKey
      ) {
        setBlockPick(null);
      }
      const combo = comboOf(e);
      if (!combo) return;
      if (isTextSelectionCombo(combo) && inLaunchEditorField()) return;
      // ⌘[ é "voltar de aba" — menos dentro do editor de código, onde é do
      // CodeMirror (desindentar); lá o voltar é ⌘⌥←.
      const backRoute = tabBackRoute(
        combo,
        bindings,
        Boolean((document.activeElement as HTMLElement | null)?.closest?.(".cm-editor")),
      );
      if (backRoute === "native") return;
      // ⌘⇧↩ na caixa de prompt é dela (quebra a linha), não maximizar.
      if (paneZoomRoute(combo, bindings, richInputFocused.current) === "native") return;
      if (backRoute === "back") {
        e.preventDefault();
        e.stopPropagation();
        if (!e.repeat) runAction("tabBack");
        return;
      }
      const action = (Object.keys(bindings) as KeyAction[]).find(
        (a) => bindings[a] === combo,
      );
      // Copiar, colar e selecionar no editor de launch config são do campo em
      // foco, nunca do terminal atrás dele.
      if (launchEditing && action && isTerminalAction(action)) return;
      // Blocos marcados fazem o ⌘C copiar os blocos. Perde para quem tem
      // seleção de texto de verdade: quem destacou algo quer aquilo, não o
      // cartão que ficou aceso de antes.
      if (action === "copy" && blockPickRef.current) {
        const pick = blockPickRef.current;
        const entry = getTerm(activeId);
        const text = window.getSelection();
        const busy =
          (text && !text.isCollapsed) ||
          (isTermFocused(entry) && entry?.term.hasSelection());
        if (pick.session === activeId && !busy) {
          e.preventDefault();
          e.stopPropagation();
          if (e.repeat) return;
          const chosen = pickedBlocks(
            pick.selection,
            blocksRef.current[activeId ?? ""] ?? [],
          );
          if (chosen.length > 0) {
            void writeClipboardText(blocksMarkdown(chosen)).catch(() => {});
          }
          return;
        }
      }
      if (action && isTerminalAction(action)) {
        const entry = getTerm(activeId);
        const focused = isTermFocused(entry);
        if (action === "search") {
          if (!entry || (!focused && !searchOpen)) return;
          e.preventDefault();
          e.stopPropagation();
          if (e.repeat) return;
          setSearchOpen((v) => !v);
          return;
        }
        if (action === "paste") {
          const active = document.activeElement;
          const route = pasteKeyRoute({
            termFocused: focused,
            focusIdle: !active || active === document.body,
            termShown: Boolean(entry?.term.element?.offsetParent),
          });
          if (!entry || !activeId || route === "native") return;
          e.preventDefault();
          e.stopPropagation();
          if (e.repeat) return;
          suppressNativePaste();
          if (!focused && !ownsLineRef.current[activeId]) entry.term.focus();
          void pasteFromClipboard();
          return;
        }
        if (!entry || !focused) return;
        if (action === "copy") {
          if (!entry.term.hasSelection()) return;
          e.preventDefault();
          e.stopPropagation();
          if (e.repeat) return;
          void writeClipboardText(entry.term.getSelection()).catch(() => {});
          return;
        }
        e.preventDefault();
        e.stopPropagation();
        if (e.repeat) return;
        if (action === "selectAll") entry.term.selectAll();
        return;
      }
      if (action) {
        e.preventDefault();
        e.stopPropagation();
        if (e.repeat) return;
        runAction(action);
        return;
      }
      if (isPaneResizeChord(e)) {
        const key = e.key.toLowerCase();
        if (key === "arrowleft" || key === "arrowright") {
          e.preventDefault();
          e.stopPropagation();
          if (toLaunchEditor("resizePane")) return;
          resizeActivePane("v", key === "arrowright" ? 0.05 : -0.05);
          return;
        }
        if (key === "arrowup" || key === "arrowdown") {
          e.preventDefault();
          e.stopPropagation();
          if (toLaunchEditor("resizePane")) return;
          resizeActivePane("h", key === "arrowdown" ? 0.05 : -0.05);
          return;
        }
      }
      if (isTabDigitChord(e) && e.key >= "1" && e.key <= "9") {
        // Consome o chord SEMPRE (mesmo já na aba, ou aba inexistente), senão o
        // dígito vaza pro xterm e é digitado no shell.
        e.preventDefault();
        e.stopPropagation();
        if (e.repeat) return;
        const index = Number(e.key) - 1;
        if (toLaunchEditor("goToTab", index)) return;
        const target = activeWorkspace?.tabs[index];
        if (target) void activateTab(target.id);
        return;
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [
    orbitOpen,
    activeId,
    searchOpen,
    pasteFromClipboard,
    bindings,
    runAction,
    launchEditing,
    toLaunchEditor,
    resizeActivePane,
    activeWorkspace,
  ]);

  const open = sidebar === "open";
  const agentQueueOpen =
    activeWorkspace?.side_view === "agent-queue" ||
    !!activeWorkspace?.side_view?.startsWith("agents:");

  const worktreeSessionOf = (w: Workspace): Session | null => {
    for (const tab of w.tabs) {
      if (!tab.root) continue;
      for (const sid of leafSessions(tab.root)) {
        const session = sessionById.get(sid);
        if (session?.worktree) return session;
      }
    }
    return null;
  };

  /** Cor de um grupo manual: a do grupo de hosts de mesmo nome, se houver;
   *  senão a da primeira sessão colorida dele. Sem nenhuma, neutro. */
  const groupColor = (name: string): string | null =>
    hostGroups.find((g) => g.name === name)?.color ??
    layout.workspaces.find((w) => w.group === name && w.color)?.color ??
    null;

  // "Mover para janela" (item 21, Q4): a sessão segue rodando, só troca de
  // dono; a janela de destino não rouba o foco. O toast diz para onde foi e
  // o "Ir" leva até lá — o core roteia a ativação para a janela dona e a traz
  // para a frente. `to` nulo: "Nova janela".
  const moveToWindow = async (w: Workspace, to: string | null) => {
    try {
      const dest = await moveWorkspaceToWindow(w.id, to);
      const dir = workspaceCwd(w) ?? w.repo_root;
      const session = w.name_locked ? w.name : dir ? basename(dir) : w.name;
      // A janela nova ainda não estava na vista: o nome vem da que o core
      // manda depois da mudança.
      const view = await windowsState().catch(() => null);
      pushToast({
        title: t("windowMoved", {
          session,
          window: windowName(view, dest) ?? windowName(windowView, dest) ?? "",
        }),
        action: {
          label: t("windowMovedGo"),
          run: () => void activateWorkspace(w.id).catch(() => {}),
        },
      });
    } catch (error) {
      toastError(t("windowMoveFailed"), error);
    }
  };

  // Menu ⋯ da sessão no quadro SessionMenu: seção "Sessão"; Cor e grupo em
  // submenu (cores em grade, grupos com o quadradinho de cor, Novo grupo…).
  const renderWorkspaceMenuItems = (
    w: Workspace,
    branch: string | undefined,
    M: MenuParts,
  ) => (
    <>
      <div className="px-3 pb-1 pt-2 text-[11px] font-semibold uppercase leading-4 tracking-[0.04em] text-tyba-text-faint">
        {t("menuSession")}
      </div>
      <M.Item
        onSelect={() => setPrompt({ kind: "rename", ws: w })}
      >
        <TextT size={18} className="shrink-0" />
        {t("menuRename")}
      </M.Item>
      <M.Sub>
        <M.SubTrigger>
          <FolderSimple size={18} className="shrink-0" />
          {t("menuColorGroup")}
        </M.SubTrigger>
        <M.SubContent className="flex w-[220px] flex-col gap-0.5 p-2">
          <div className="px-2.5 py-1.5 text-[11px] font-semibold uppercase tracking-[0.04em] text-tyba-text-faint">
            {t("menuColor")}
          </div>
          {/* As seis do quadro, numa linha e na ordem dele: sem cor, azul,
              amarelo, verde, vermelho e violeta. Ciano e magenta, que no
              claro repetem o azul e o vermelho, só aparecem fora dele. */}
          <div className="grid grid-cols-6 gap-2 px-2.5 pb-2 pt-1">
            <button
              aria-label={t("noColor")}
              title={t("noColor")}
              onClick={() => void setWorkspaceColor(w.id, null)}
              className={`size-[22px] rounded-[7px] bg-tyba-raised ${
                !w.color
                  ? "shadow-[0_0_0_2px_var(--tyba-paper-solid),0_0_0_4px_var(--tyba-blue)]"
                  : "shadow-[inset_0_0_0_1px_var(--tyba-mk-swatch-line,var(--tyba-border-strong))]"
              }`}
            />
            {SESSION_COLORS.map((c) => (
              <button
                key={c}
                aria-label={c}
                title={c}
                onClick={() => void setWorkspaceColor(w.id, c)}
                className={`size-[22px] rounded-[7px] ${
                  LIGHT_REPEATED_COLORS.has(c) ? "tyba-mk-hide" : ""
                } ${
                  w.color === c
                    ? "shadow-[0_0_0_2px_var(--tyba-paper-solid),0_0_0_4px_var(--tyba-blue)]"
                    : "shadow-[inset_0_0_0_1px_var(--tyba-mk-swatch-line,var(--tyba-line))]"
                }`}
                style={{ background: colorFill(c) }}
              />
            ))}
          </div>
          <div className="px-2.5 py-1.5 text-[11px] font-semibold uppercase tracking-[0.04em] text-tyba-text-faint">
            {t("menuMoveToGroup")}
          </div>
          {groupNames.map((name) => {
            const color = groupColor(name);
            return (
              <M.Item
                key={name}
                className={`h-[34px] gap-2.5 px-2.5 text-[13.5px] ${
                  w.group === name ? "tyba-pill-on font-semibold" : ""
                }`}
                onSelect={() =>
                  void setWorkspaceGroup(w.id, w.group === name ? null : name)
                }
              >
                <span
                  aria-hidden
                  className={`size-2 shrink-0 rounded-[3px] ${color ? "" : "bg-tyba-text-faint"}`}
                  style={color ? { background: colorFill(color) } : undefined}
                />
                <span className="min-w-0 flex-1 truncate">{name}</span>
              </M.Item>
            );
          })}
          <M.Item
            className="h-[34px] gap-2.5 px-2.5 text-[13.5px]"
            onSelect={() => setPrompt({ kind: "group", ws: w })}
          >
            <Plus size={15} className="shrink-0" />
            {t("newGroup")}
          </M.Item>
        </M.SubContent>
      </M.Sub>
      {isSeparate(windowView) && (
        // Item 21 (Q4): mesmo desenho do submenu de grupo — as janelas
        // abertas menos a dona, com quantas sessões cada uma tem, e "Nova
        // janela", que abre uma janela só com esta sessão.
        <M.Sub>
          <M.SubTrigger>
            <AppWindow size={18} className="shrink-0" />
            {t("menuMoveToWindow")}
          </M.SubTrigger>
          <M.SubContent className="flex w-[220px] flex-col gap-0.5 p-2">
            <div className="px-2.5 py-1.5 text-[11px] font-semibold uppercase tracking-[0.04em] text-tyba-text-faint">
              {t("menuOpenWindows")}
            </div>
            {moveTargets(windowView, w.id).map((o) => (
              <M.Item
                key={o.id}
                className="h-[34px] gap-2.5 px-2.5 text-[13.5px]"
                onSelect={() => void moveToWindow(w, o.id)}
              >
                <AppWindow size={15} className="shrink-0" />
                <span className="min-w-0 flex-1 truncate">{o.name}</span>
                <span className="text-[12px] text-tyba-text-faint">{o.sessions}</span>
              </M.Item>
            ))}
            <M.Separator />
            <M.Item
              className="h-[34px] gap-2.5 px-2.5 text-[13.5px]"
              onSelect={() => void moveToWindow(w, null)}
            >
              <Plus size={15} className="shrink-0" />
              {t("newWindow")}
            </M.Item>
          </M.SubContent>
        </M.Sub>
      )}
      {w.group && (
        <M.Item
          
          onSelect={() => void setWorkspaceGroup(w.id, null)}
        >
          <ArrowBendUpLeft size={18} className="shrink-0" />
          {t("menuLeaveGroup")}
        </M.Item>
      )}
      {/* Divide o painel ativo, a mesma ação do atalho e da paleta: por isso
          só aparece no menu da sessão que está na tela. */}
      {w.id === layout.active_workspace && activeTab?.active_pane && (
        <M.Item
          
          onSelect={() => void splitActive("v")}
        >
          <Columns size={18} className="shrink-0" />
          {t("splitRight")}
          <Shortcut combo={bindings.splitRight} className="ml-auto" />
        </M.Item>
      )}
      <M.Separator />
      {branch && (
        <M.Item onSelect={() => copyText(branch)}>
          <Copy size={18} className="shrink-0" />
          {t("copyBranch")}
        </M.Item>
      )}
      {w.repo_root && (
        <M.Item
          
          onSelect={() => copyText(w.repo_root as string)}
        >
          <FolderSimple size={18} className="shrink-0" />
          {t("menuCopyDir")}
        </M.Item>
      )}
      <M.Item
        onSelect={() => toggleWorkspaceDetails(w.id)}
      >
        {detailsFor(w.id) ? (
          <EyeSlash size={18} className="shrink-0" />
        ) : (
          <Eye size={18} className="shrink-0" />
        )}
        {detailsFor(w.id) ? t("detailsHide") : t("detailsShow")}
      </M.Item>
      {worktreeSessionOf(w) && (
        <M.Item
          
          onSelect={() => {
            const target = worktreeSessionOf(w);
            if (target) void openDiffContentTab(target.id).catch(() => {});
          }}
        >
          <GithubLogo size={18} className="shrink-0" />
          {t("diffReviewAction")}
        </M.Item>
      )}
      <M.Separator />
      <M.Item variant="destructive" onSelect={() => void killWorkspace(w.id)}>
        <Trash size={18} className="shrink-0" />
        {t("killSession")}
      </M.Item>
    </>
  );

  /** O ponto de estado de um workspace (regra em `lib/sessionCard`): o do
   *  ícone da sessão e, somado, o do cabeçalho do grupo. */
  const workspaceDotOf = (w: Workspace) => {
    if (isConfigWorkspace(w) || isWorktreesWorkspace(w)) return "idle" as const;
    const sessionsOf = new Set(
      w.tabs.flatMap((tab) => (tab.root ? leafSessions(tab.root) : [])),
    );
    return sessionDot({
      approvals: approvals.filter((a) => sessionsOf.has(a.session_id)).length,
      agentRank: workspaceAgentStatus(w)?.visual.rank ?? null,
      commandRunning: workspaceCommand(w) != null,
    });
  };

  // De onde branch e diff de uma linha vêm (regra 23) — a decisão mora em
  // `sidebarChips`, testada; aqui só se junta o estado.
  const workspaceChipsOf = (w: Workspace) => {
    const gitDir = workspaceGitDir(w);
    const snapshot = gitDir ? snapshotForDir(repoSnapshots, gitDir) : undefined;
    const remoteSessionId =
      isConfigWorkspace(w) || isWorktreesWorkspace(w) ? null : workspaceRemoteSessionId(w);
    return sidebarChips({
      remote: remoteSessionId !== null,
      showStatus: showGitStatus,
      chips: remoteSessionId ? remoteChips[remoteSessionId] : undefined,
      local: { branch: snapshot?.branch, status: snapshot?.status },
    });
  };

  // O agente digitado no pane (palpite de tela ou sonda de processo) também
  // dá o logo e o nome da linha, não só o lançado pelo TYBA.
  const workspaceAgentNameOf = (w: Workspace): string | null => {
    if (isConfigWorkspace(w) || isWorktreesWorkspace(w)) return null;
    const agentStatus = workspaceAgentStatus(w);
    return (
      workspaceAgent(w) ??
      (agentStatus?.observed ? agentLabelOf(agentStatus.observed.agent) : null) ??
      agentFromCommand(workspaceCommand(w))
    );
  };

  /** O que a linha mostra, no formato dos chips de filtro (quadro SidebarFiltros). */
  const workspaceFacetsOf = (w: Workspace): SessionFacets => {
    const ids = w.tabs.flatMap((tab) => (tab.root ? leafSessions(tab.root) : []));
    const allExited =
      ids.length > 0 && ids.every((id) => sessionById.get(id)?.status.state === "exited");
    return {
      agent: workspaceAgentNameOf(w),
      branch: workspaceChipsOf(w).branch ?? null,
      folder: workspaceCwd(w) ?? w.repo_root ?? null,
      state: sessionFilterState(workspaceDotOf(w), allExited),
    };
  };

  // Os chips filtram o que a busca por texto deixou (E entre todos); os
  // valores de cada menu saem dessas mesmas linhas.
  // A busca por texto vale só para a lista aberta: o trilho (fechada) lista
  // todas, como com os filtros do funil — filtrado, ele esconderia sessões
  // sem sinal nenhum.
  const searchedGroups = searchSidebarGroups(
    sessionQuery.trim() ? allSidebarGroups : sidebarGroups,
    sessionQuery,
    workspaceCwd,
  );
  const searchedRows = searchedGroups.flatMap((g) => g.list);
  const facetsById = new Map(searchedRows.map((w) => [w.id, workspaceFacetsOf(w)]));
  const activeFilters = activeSessionFilterCount(sessionFilters);
  const visibleGroups =
    activeFilters === 0
      ? searchedGroups
      : searchedGroups
          .map((g) => ({
            ...g,
            list: g.list.filter((w) => {
              const facets = facetsById.get(w.id);
              return facets
                ? showsInFilteredList(facets, sessionFilters, w.id === layout.active_workspace)
                : false;
            }),
          }))
          .filter((g) => g.list.length > 0);
  const visibleRowCount = visibleGroups.reduce((n, g) => n + g.list.length, 0);

  // Funil da busca (quadro SidebarFiltrosV2, F1): nenhum chip parado; o
  // funil abre o menu e só o filtro aceso vira chip, com o X que o tira.
  const folderLabels = folderFilterLabels(
    [...facetsById.values()].flatMap((f) => (f.folder ? [f.folder] : [])),
  );
  const filterLabelOf = (key: SessionFilterKey, v: string) =>
    key === "state"
      ? t(`sessionFilterState_${v}`)
      : key === "folder"
        ? (folderLabels.get(v) ?? basename(v))
        : v;
  const filterValuesOf = (key: SessionFilterKey) =>
    key === "state"
      ? [...SESSION_FILTER_STATES]
      : sessionFilterValues([...facetsById.values()], key);
  const removeFilter = (key: SessionFilterKey) =>
    setSessionFilters((prev) => {
      const next = { ...prev };
      delete next[key];
      return next;
    });

  /** Os valores de uma chave no menu do funil, com ✓ no escolhido. */
  const renderFilterOptions = (key: SessionFilterKey, icon?: React.ReactNode) =>
    filterValuesOf(key).map((v) => {
      const on = sessionFilters[key] === v;
      return (
        <DropdownMenuItem
          key={v}
          onSelect={() => setSessionFilters((prev) => toggleSessionFilter(prev, key, v))}
          title={filterLabelOf(key, v)}
          className={on ? "bg-[var(--tyba-glass-active)]" : undefined}
        >
          {icon}
          <span className="min-w-0 truncate">{filterLabelOf(key, v)}</span>
          {on && <Check className="ml-auto text-tyba-blue" />}
        </DropdownMenuItem>
      );
    });

  /** Branch e Pasta: um item com "…" que abre os valores ao lado. */
  const renderFilterSub = (key: "branch" | "folder", icon: React.ReactNode) => (
    <DropdownMenuSub>
      <DropdownMenuSubTrigger disabled={filterValuesOf(key).length === 0}>
        {icon}
        <span>{t(`sessionFilter_${key}`)}…</span>
      </DropdownMenuSubTrigger>
      <DropdownMenuSubContent className="w-[180px]">
        {renderFilterOptions(key)}
      </DropdownMenuSubContent>
    </DropdownMenuSub>
  );

  const renderFilterMenu = () => (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          aria-label={t("sessionFilterMenu")}
          title={t("sessionFilterMenu")}
          className={`relative grid size-[30px] shrink-0 place-items-center rounded-[8px] outline-none focus-visible:outline-2 focus-visible:outline-ring ${
            activeFilters > 0
              ? "bg-[var(--tyba-brand-soft,color-mix(in_oklab,var(--tyba-blue)_10%,transparent))] text-tyba-blue"
              : "text-tyba-text-muted hover:text-tyba-text"
          }`}
        >
          <Funnel size={16} />
          {activeFilters > 0 && (
            <span className="absolute top-0.5 right-0.5 h-3.5 min-w-3.5 rounded-full bg-tyba-blue px-[3px] text-center text-[10px] leading-[14px] text-white">
              {activeFilters}
            </span>
          )}
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-[220px]">
        {filterValuesOf("agent").length > 0 && (
          <DropdownMenuLabel>{t("sessionFilter_agent")}</DropdownMenuLabel>
        )}
        {renderFilterOptions("agent", <Sparkle />)}
        <DropdownMenuLabel>{t("sessionFilter_state")}</DropdownMenuLabel>
        {renderFilterOptions("state")}
        <DropdownMenuLabel>
          {t("sessionFilter_branch")} · {t("sessionFilter_folder")}
        </DropdownMenuLabel>
        {renderFilterSub("branch", <Tag />)}
        {renderFilterSub("folder", <FolderSimple />)}
      </DropdownMenuContent>
    </DropdownMenu>
  );

  /** O filtro aceso vira chip sob a busca: rótulo, valor em negrito e X. */
  const renderActiveFilterChip = (key: SessionFilterKey) => {
    const value = sessionFilters[key];
    if (value === undefined) return null;
    const label = t(`sessionFilter_${key}`);
    const valueLabel = filterLabelOf(key, value);
    return (
      <FilterChip
        key={key}
        label={label}
        active
        value={<span className="inline-block max-w-[96px] truncate align-bottom">{valueLabel}</span>}
        title={`${label} ${valueLabel}`}
        aria-label={t("sessionFilterActiveLabel", { label, value: valueLabel })}
        // Pelo teclado, Backspace/Delete no chip aceso tira o filtro.
        onKeyDown={(e) => {
          if (isRemoveFilterKey(e.key)) {
            e.preventDefault();
            removeFilter(key);
          }
        }}
        onRemove={() => removeFilter(key)}
      />
    );
  };

  const renderWorkspace = (w: Workspace) => {
    const isActive = w.id === layout.active_workspace;
    // Achada pela busca numa outra janela (item 21): leva o nome dela.
    const elsewhere = otherWindowName(windowView, w.id);
    const isConfig = isConfigWorkspace(w);
    const isWtView = isWorktreesWorkspace(w);
    const showDetails = open && detailsFor(w.id) && !isConfig && !isWtView;
    const sshHost = workspaceSshHost(w);
    const displayDir = workspaceCwd(w) ?? w.repo_root;
    // Nome automático segue o cwd vivo (cd troca o contexto da sessão);
    // renomeou de propósito → o nome escolhido fica.
    const displayName = w.name_locked
      ? w.name
      : displayDir
        ? basename(displayDir)
        : w.name;
    const chips = workspaceChipsOf(w);
    const branch = chips.branch ?? undefined;
    const gitStatus = chips.status;
    const runningCmd = isConfig || isWtView ? null : workspaceCommand(w);
    const agentStatus = isConfig || isWtView ? null : workspaceAgentStatus(w);
    const hoverAgent = workspaceAgentNameOf(w);
    const agentLabel = agentStatus ? t(agentStatus.visual.labelKey) : null;
    const agentDetail = (() => {
      if (!agentStatus) return null;
      // Quadro: "claude rodando" — o nome já vem do `hoverAgent`; aqui o estado.
      // O do hook do servidor (aba de host): o rótulo do local, sem o shell.
      if (agentStatus.observed || agentStatus.remote) return agentLabel;
      const status = agentStatus.session.status;
      if (status.state === "awaiting_input" && status.hint) return status.hint;
      if (status.state === "failed") return status.reason;
      if (status.state === "running" && runningCmd) return runningCmd;
      return hoverAgent ?? agentLabel;
    })();
    // Linha de estado do quadro ("claude em andamento"): quem é e o que faz;
    // a pergunta pendente ou o motivo da falha no lugar do estado quando há.
    const agentLine = agentStatus
      ? [
          hoverAgent,
          agentDetail && agentDetail !== hoverAgent ? agentDetail : agentLabel,
        ]
          .filter(Boolean)
          .join(" ")
      : null;
    const workspaceSessions = new Set(
      w.tabs.flatMap((tab) => (tab.root ? leafSessions(tab.root) : [])),
    );
    const ports = workspacePorts(sessionPorts, workspaceSessions);
    const portsChip = chipText(ports);
    // Perfis (P4): a etiqueta do perfil na linha de estado; fixado leva o
    // pino, e fixado num perfil removido diz o que vale (PerfilNaSessao 11).
    // Só o pane em foco da aba ativa, o mesmo da pasta do cartão.
    const wsProfileOf = isConfig || isWtView ? null : workspaceProfileSession(w, sessionById);
    const wsProfileView = wsProfileOf ? sessionProfileView(wsProfileOf.session, accountProfiles) : null;
    const wsProfile =
      wsProfileView?.kind === "gone" ? (
        <span className="shrink-0 text-tyba-text-faint" title={t("profileRemovedUsingDefault")}>
          {t("profileRemovedUsingDefault")}
        </span>
      ) : wsProfileView && (wsProfileView.kind === "pinned" || wsProfileView.kind === "auto") && wsProfileView.profile ? (
        <ProfileChip
          name={wsProfileView.profile.name}
          color={wsProfileView.profile.color}
          small
          pinned={wsProfileView.kind === "pinned"}
        />
      ) : null;
    // T4g: o aparelho do tailnet numa sessão daqui, como etiqueta azul.
    const wsVisitors =
      isConfig || isWtView
        ? []
        : [
            ...new Set(
              tailnetHereList
                .filter((h) => h.here && workspaceSessions.has(h.sessionId))
                .map((h) => h.device),
            ),
          ];
    const wsVisitor =
      wsVisitors.length === 0
        ? null
        : wsVisitors.length === 1
          ? (tailnetHereList.find((h) => h.device === wsVisitors[0])?.name ??
            t("tailnetDeviceFallback"))
          : t("tailnetVisitors", { count: wsVisitors.length });
    const dot = workspaceDotOf(w);
    // O ponto do ícone (quadro: `sdot`): pedir alguém vence; depois o estado
    // do agente; um comando rodando numa sessão sem agente.
    const iconDot =
      isConfig || isWtView
        ? null
        : dot === "attention"
          ? SESSION_DOT_CLASS.attention
          : agentStatus
            ? agentStatus.visual.dotClass
            : dot === "running"
              ? SESSION_DOT_CLASS.running
              : null;
    const workspaceButton = (
      <button
        key={w.id}
        onClick={() => void activateWorkspace(w.id)}
        style={
          w.color && !isActive
            ? {
                background: `color-mix(in srgb, var(--tyba-${w.color}) 8%, transparent)`,
              }
            : undefined
        }
        // Item do quadro Sidebar (`mk-sb-item ses`): ícone, nome e a linha de
        // estado embaixo; o ativo é o cartão branco do Muriki.
        className={`group relative flex shrink-0 gap-3 overflow-hidden rounded-[8px] text-[14px] transition-colors ${
          open ? "items-start px-3 py-2" : "h-9 items-center justify-center px-0"
        } ${
          isActive
            ? "tyba-pill-on font-semibold text-tyba-text"
            : "text-tyba-text-muted hover:bg-tyba-raised/50 hover:text-tyba-text"
        }`}
      >
        <span className={`relative inline-flex shrink-0 ${open ? "mt-px" : ""}`}>
          {isWtView ? (
            <SquaresFour size={18} className="shrink-0" />
          ) : isConfig ? (
            <GearSix size={18} className="shrink-0" />
          ) : w.kind === "docker" ? (
            <DockerIcon
              size={18}
              style={w.color ? { color: `var(--tyba-${w.color})` } : undefined}
              className={`shrink-0 ${isActive && !w.color ? "text-tyba-cyan" : ""}`}
            />
          ) : hoverAgent ? (
            agentGlyph(hoverAgent, 18)
          ) : (
            <ShellGlyph
              size={18}
              style={w.color ? { color: `var(--tyba-${w.color})` } : undefined}
              className={isActive && !w.color ? "text-tyba-text" : undefined}
            />
          )}
          {iconDot && (
            <span
              role="img"
              aria-label={t(SESSION_DOT_LABEL_KEY[dot])}
              title={agentLabel ?? t(SESSION_DOT_LABEL_KEY[dot])}
              className={`tyba-sdot absolute -right-[3px] -top-0.5 size-[7px] rounded-full shadow-[0_0_0_2px_var(--tyba-paper-solid)] ${iconDot}`}
            />
          )}
        </span>
        {open && (
          <>
            <span className="flex min-w-0 flex-1 flex-col items-start">
              <span className="flex w-full min-w-0 items-center gap-2 leading-[var(--tyba-mk-ses-lh,22px)]">
                <span className="min-w-0 flex-1 truncate text-left">
                  {isConfig
                    ? t("settings")
                    : isWtView
                      ? t("workspaceView")
                      : displayName}
                </span>
                {elsewhere && (
                  <span className="shrink-0 text-[11px] font-medium text-tyba-text-faint">
                    {elsewhere}
                  </span>
                )}
              </span>
              {showDetails && (
                <span className="w-full truncate text-left font-mono text-[10.5px] font-medium leading-[15px] text-tyba-text-faint">
                  {sshHost
                    ? sshHost
                    : displayDir
                      ? compactPath(displayDir)
                      : "~"}
                </span>
              )}
              {!isConfig && !isWtView && (agentLine || runningCmd || branch || showDetails || wsProfile || wsVisitor) && (
                <span className="flex w-full min-w-0 items-center gap-1.5 font-mono text-[10.5px] font-medium leading-4">
                  {wsProfile}
                  {wsVisitor && (
                    <span className="inline-flex max-w-[120px] shrink-0 items-center gap-1 rounded-[5px] bg-tyba-blue/12 px-1.5 text-tyba-blue">
                      <Laptop size={11} className="shrink-0" />
                      <span className="min-w-0 truncate">{wsVisitor}</span>
                    </span>
                  )}
                  {agentStatus && agentLine ? (
                    <span
                      className={`flex min-w-0 items-center gap-1.5 ${agentStatus.visual.textClass}`}
                      title={agentLabel ?? undefined}
                    >
                      <span
                        aria-hidden
                        className={`size-[7px] shrink-0 rounded-full ${agentStatus.visual.dotClass}`}
                      />
                      <span className="min-w-0 truncate">
                        {agentLine}
                        {/* S3d: o último estado fica com a conexão fora do ar. */}
                        {agentStatus.remote &&
                          (agentStatus.session.connection === "reconnecting" ||
                            agentStatus.session.connection === "dropped") && (
                            <span className="text-tyba-text-faint">
                              {` · ${t("remoteNoConnection")}`}
                            </span>
                          )}
                      </span>
                    </span>
                  ) : runningCmd ? (
                    <span className="min-w-0 truncate text-tyba-text-muted">
                      {runningCmd}
                    </span>
                  ) : branch ? (
                    // A branch cede a linha quando há agente ou comando: os
                    // dois lado a lado truncavam e nenhum ficava legível.
                    <span title={branch} className="min-w-0 truncate text-tyba-text-muted">
                      ⎇ {branch}
                    </span>
                  ) : null}
                  {showDetails && (gitStatus?.dirty || chips.remoteChanged != null) && (
                    <span
                      title={
                        gitStatus?.dirty
                          ? t("gitChanges", { count: gitStatus.changed })
                          : t("toolbarRemoteDiff")
                      }
                      className="flex shrink-0 items-center gap-1"
                    >
                      <span className="size-1.5 shrink-0 rounded-full bg-tyba-amber-fill" />
                      {gitStatus?.dirty ? (
                        <DiffStat status={gitStatus} size="lg" />
                      ) : (
                        // O servidor responde só quantos arquivos mudaram
                        // (regra 24): o número sozinho é o que o `DiffStat`
                        // desenha quando não há linhas a mostrar.
                        <span className="leading-none text-tyba-amber">
                          {chips.remoteChanged}
                        </span>
                      )}
                    </span>
                  )}
                  {/* As portas que os processos desta sessão abriram
                      (Serviços e portas), discretas no fim da linha. */}
                  {showDetails && portsChip && (
                    <span
                      title={t("servicesChip", { ports: ports.map((p) => `:${p}`).join(" ") })}
                      className="ml-auto flex shrink-0 items-center gap-1 leading-none text-tyba-text-faint"
                    >
                      <span aria-hidden className="size-1 shrink-0 rounded-full bg-tyba-green-fill" />
                      {portsChip}
                    </span>
                  )}
                </span>
              )}
            </span>
            {!isConfig && !isWtView && w.tabs.length > 1 && (
              <span
                title={t("sessionPanes", { count: w.tabs.length })}
                className={`mt-[3px] shrink-0 font-mono text-[10.5px] font-medium text-tyba-text-faint ${
                  menuWorkspace === w.id ? "hidden" : "group-hover:hidden"
                }`}
              >
                {w.tabs.length}
              </span>
            )}
            {!isConfig && (
            <DropdownMenu
              onOpenChange={(o) => setMenuWorkspace(o ? w.id : null)}
            >
              <DropdownMenuTrigger asChild>
                <span
                  role="button"
                  aria-label={t("sessionOptions")}
                  onClick={(e) => e.stopPropagation()}
                  className={`mt-[3px] rounded-[3px] text-tyba-text-faint hover:text-tyba-text ${
                    menuWorkspace === w.id ? "" : "hidden group-hover:block"
                  }`}
                >
                  <DotsThree size={16} weight="bold" />
                </span>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start" className="w-[248px]">
                {renderWorkspaceMenuItems(w, branch, DROPDOWN_MENU_PARTS)}
              </DropdownMenuContent>
            </DropdownMenu>
            )}
          </>
        )}
      </button>
    );
    if (isConfig) return workspaceButton;
    const sideDiff =
      open && w.side_view?.startsWith("diff:") ? w.side_view : null;
    return (
      <div key={w.id} className="flex shrink-0 flex-col">
        <HoverCard>
          <ContextMenu
            onOpenChange={(o) => setMenuWorkspace(o ? w.id : null)}
          >
            <ContextMenuTrigger asChild>
              <HoverCardTrigger asChild>{workspaceButton}</HoverCardTrigger>
            </ContextMenuTrigger>
            <ContextMenuContent className="w-[248px]">
              {renderWorkspaceMenuItems(w, branch, CONTEXT_MENU_PARTS)}
            </ContextMenuContent>
          </ContextMenu>
          {menuWorkspace !== w.id && (
            <SessionHoverCard
              name={displayName}
              path={sshHost ?? workspaceCwd(w) ?? w.repo_root}
              branch={branch}
              status={gitStatus}
              runner={hoverAgent}
              runnerIcon={hoverAgent ? agentGlyph(hoverAgent, 11) : null}
              runningCommand={runningCmd}
              agentVisual={agentStatus?.visual ?? null}
              tabs={w.tabs.length}
              group={w.group}
              color={w.color}
            />
          )}
        </HoverCard>
        {sideDiff && (
          <div className="group/diff flex h-7 shrink-0 items-center gap-2 rounded-[6px] pl-9 pr-2 text-[12px] text-tyba-text-faint transition-colors hover:bg-tyba-raised/50 hover:text-tyba-text-muted">
            <button
              onClick={() => void activateWorkspace(w.id)}
              className="flex h-full min-w-0 flex-1 items-center gap-1.5"
            >
              <GitDiff size={13} className="shrink-0" />
              <span className="min-w-0 flex-1 truncate text-left">
                {t("diffPaneLabel", {
                  title: sessionById.get(sideDiff.slice(5))?.title ?? "?",
                })}
              </span>
            </button>
            <span
              role="button"
              aria-label={t("diffPaneClose")}
              onClick={() => void closeSideView(w.id).catch(() => {})}
              className="rounded-[3px] opacity-0 transition-opacity hover:text-tyba-text group-hover/diff:opacity-100"
            >
              <X size={11} weight="bold" />
            </span>
          </div>
        )}
      </div>
    );
  };

  /**
   * O painel de uma sessão da grade: terminal, blocos e a linha do TYBA.
   * Fora do `map` do render para o nó Terminal do Orbit desenhar o mesmo
   * painel (ver `TerminalPaneHost`).
   *
   * `orbit` é o painel dentro do nó: sem `paneRect` (o nó não está no
   * layout do core), sempre visível, e nada do que é da grade — foco de
   * painel do core, split, busca, avisos e convites (que abrem ou mexem em
   * sessões da grade). `zoom` é o do canvas; ausente no modo foco.
   */
  const renderPane = (
    s: Session,
    paneRect: NonNullable<typeof paneLayout>["panes"][number] | null,
    orbit: { zoom?: number; hostedAgent?: "claude" | "codex" | null } | null = null,
  ) => {
    const bare = orbit !== null;
    const nodeZoom = orbit?.zoom;
    // O claude/codex com as ferramentas do Orbit no shell do nó (quadro
    // OrbitTerminalTyba, B).
    const hostedAgent = orbit?.hostedAgent ?? null;
    // O terminal e os blocos medem em % da ÁREA DE CONTEÚDO do
    // painel — o painel menos a linha do TYBA, que mora no
    // rodapé dele. Ver o invólucro abaixo.
    const pane = paneRect || bare ? PANE_BOX : null;
    const line = paneLines.get(s.id);
    // Em modo prompt o terminal ocupa uma faixa FIXA embaixo: a
    // lista de blocos a cobre quando ocioso e a revela quando um
    // comando roda, sem nunca redimensionar o PTY. Alt-screen é
    // a exceção — `vim` precisa do painel inteiro.
    const blocked =
      (promptModes[s.id] ?? false) &&
      !(altScreens[s.id] ?? false);
    const terminalBox =
      pane && blocked ? termRect(pane) : pane;
    const detected = detectedBySession.get(s.id) ?? null;
    // O cartão do daemon remoto deste pane e o Host dele (RemotoR1).
    const daemonNote = daemonNotes[s.id];
    const daemonHost = daemonNote
      ? sshHosts.find((h) => h.id === daemonNote.hostId)
      : undefined;
    const sshHostId =
      s.kind.type === "ssh" ? s.kind.host_id : null;
    // Sessão no daemon de um Host (R2): o alias para as faixas e o véu.
    const daemonHostId = hostDaemonId(s);
    const daemonHostAlias = daemonHostId
      ? (sshHosts.find((h) => h.id === daemonHostId)?.alias ?? daemonHostId)
      : null;
    const resumeInvite = showAgentResumeInvite(
      s,
      resumableAgents.get(s.id),
      dismissedResumeInvites.has(s.id),
    );
    // No nó, o agente que toma o painel deixa no lugar da linha "O claude
    // está com o teclado deste pane." — na MESMA altura da linha, para o PTY
    // não mudar de tamanho quando ele entra e sai.
    const keyboardAgent =
      bare && blocked && !line?.visible
        ? (hostedAgent ?? (detected ? agentBinaryName(detected.kind) : null))
        : null;
    // A faixa da sessão remota: a linha que explica por que ela
    // é comum, ou o agente rodando no servidor sem jaula. Uma
    // só — as duas ocupam o mesmo lugar do pane.
    const remoteNotice = sshHostId
      ? paneNotice({
          integration: integrations[s.id],
          agent: remoteAgentNotice({
            command: sessionCommands[s.id],
            confirmed: remoteAgents[s.id],
          }),
        })
      : null;
    // Cabeçalho de 24px do painel, só com o terminal dividido (quadro
    // ShellSplit): ícone, nome, estado do agente ou o comando que roda com a
    // porta, e o fechar no hover. Maximizar ainda não existe.
    const splitHeader =
      !bare && paneRect !== null && (paneLayout?.panes.length ?? 0) > 1;
    const paneDimmed = splitHeader && s.id !== activeId;
    const paneCommand = sessionCommands[s.id]?.running
      ? (sessionCommands[s.id]?.command ?? null)
      : null;
    const paneAgent =
      runnerLabel(s.kind) ??
      (detected ? agentBinaryName(detected.kind) : null) ??
      agentFromCommand(paneCommand);
    const paneVisual =
      s.kind.type === "agent"
        ? statusVisual(s.status, s.attention)
        : s.observed
          ? observedVisual(s.observed)
          : null;
    const panePorts = chipText(sessionPorts[s.id] ?? []);
    const paneState = paneAgent
      ? paneVisual
        ? // Quadro ShellSplit: "claude rodando · 1m 12s".
          paneVisual.labelKey === "sessionInProgress"
          ? t("sidebarRunning")
          : t(paneVisual.labelKey)
        : null
      : [paneCommand, panePorts].filter(Boolean).join(" · ") || null;
    return (
      // O painel é uma coluna: a área de conteúdo (terminal e
      // blocos) em cima, a linha do TYBA embaixo. A altura da
      // linha sai da área de conteúdo DESTE painel e de nenhum
      // outro — um resize por painel, e só quando a linha muda
      // de altura, nunca por comando.
      <div
        key={`pane-${s.id}`}
        // Atrás do editor de launch config o pane não recebe foco nem tecla.
        {...inertWhen(launchEditing && !bare)}
        className={bare ? "absolute inset-0 flex flex-col" : "tyba-pane flex flex-col"}
        data-pane-session={bare ? undefined : s.id}
        data-drop-target={!bare && dropTarget === s.id ? "" : undefined}
        ref={
          bare
            ? undefined
            : (el) => {
                const from = el && pendingReveal.current.get(s.id);
                if (el && from) {
                  pendingReveal.current.delete(s.id);
                  revealPane(el, from);
                }
              }
        }
        // Foco B (dono, 2026-11-18): com o terminal dividido, o painel sem
        // foco fica num papel um tom abaixo e apagado; o com foco não ganha
        // borda nenhuma.
        data-pane-dim={
          !bare && paneRect && (paneLayout?.panes.length ?? 0) > 1 && s.id !== activeId
            ? ""
            : undefined
        }
        style={
          bare
            ? undefined
            : paneRect
            ? {
                position: "absolute",
                left: `${paneRect.x}%`,
                top: `${paneRect.y}%`,
                width: `${paneRect.w}%`,
                height: `${paneRect.h}%`,
              }
            : { display: "none" }
        }
      >
        {splitHeader && paneRect && (
          <div
            className={`group/ph relative flex h-6 shrink-0 items-center gap-1.5 px-2.5 font-sans text-[11px] text-tyba-text-faint shadow-[inset_0_-1px_0_var(--tyba-line)] ${
              paneDimmed ? "tyba-pane-head-dim bg-tyba-text/[.03]" : ""
            }`}
          >
            {/* Quadro Z3: a alça "⠿ mover" no topo do pane, no hover. */}
            <span
              role="button"
              aria-label={t("paneGrip")}
              {...paneGripHandlers(paneRect.pane, paneCommand ?? paneAgent ?? s.title)}
              className={`absolute left-1/2 top-[3px] z-[1] flex h-[18px] -translate-x-1/2 cursor-grab touch-none select-none items-center gap-1 rounded-full bg-[var(--tyba-glass-float)] px-[7px] text-[10.5px] text-tyba-text-muted transition-opacity [box-shadow:var(--tyba-lens)] active:cursor-grabbing group-hover/ph:opacity-100 ${
                paneDrag?.from === paneRect.pane ? "opacity-100" : "opacity-0"
              }`}
            >
              <DotsSixVertical size={11} weight="bold" />
              {t("paneGrip")}
            </span>
            {paneAgent ? (
              agentGlyph(paneAgent, 11)
            ) : (
              <ShellGlyph size={12} />
            )}
            <span
              className={`shrink-0 font-semibold ${
                paneDimmed ? "text-tyba-text-muted" : "text-tyba-text"
              }`}
            >
              {paneAgent ?? s.title}
            </span>
            {paneState && (
              <span
                className={`min-w-0 truncate font-mono text-[10.5px] ${
                  paneAgent && paneVisual ? paneVisual.textClass : ""
                }`}
              >
                {paneState}
                {paneAgent && <PaneTurnTime session={s} />}
              </span>
            )}
            <button
              aria-label={t("closePane")}
              title={t("closePane")}
              onClick={() =>
                void confirmCloseRemote([s.id]).then((go) =>
                  go ? closePaneAnimated(paneRect.pane).catch(() => {}) : undefined,
                )
              }
              className="ml-auto flex size-4 shrink-0 items-center justify-center rounded-[4px] opacity-0 transition-opacity hover:bg-tyba-text/[.08] hover:text-tyba-text focus-visible:opacity-100 group-hover/ph:opacity-100"
            >
              <X size={12} />
            </button>
          </div>
        )}
        {s.kind.type === "container" && (
          <ContainerShellBanner containerId={s.kind.container_id} />
        )}
        <div
          className="tyba-pane-body relative min-h-0 flex-1"
          style={paneRect && paneDrag?.from === paneRect.pane ? { opacity: 0.45 } : undefined}
        >
          {/* R2 decisão 8: o Host de senha sem conexão aberta (quadro 8). */}
          {!bare &&
            passwordNote?.sessionId === s.id &&
            (() => {
              const host = sshHosts.find((h) => h.id === passwordNote.hostId);
              if (!host) return null;
              return (
                <div className="absolute inset-x-0 top-0 z-20">
                  <RemotePasswordNote
                    alias={host.alias}
                    passphrase={passwordNote.passphrase}
                    onOpenSsh={() => {
                      setPasswordNote(null);
                      void connectToHost(host);
                    }}
                    onClose={() => setPasswordNote(null)}
                  />
                </div>
              );
            })()}
          {/* Sessão abrindo (o shell ainda não chegou ao prompt): o Loader do
              quadro Main no meio do painel, com a etapa que o core mandou. */}
          {!bare &&
            showsBootLoader({
              kind: s.kind,
              integration: integrations[s.id],
              lineState: line?.state,
              promptMode: promptModes[s.id],
              finished: isFinishedStatus(s.status),
              blockCount: blocks[s.id]?.length ?? 0,
              agentRunning: detectedBySession.has(s.id),
              boot: shellBoots[s.id],
            }) && (
              <div className="pointer-events-none absolute inset-0 z-20 grid place-items-center">
                {(() => {
                  const step = shellBootStep(
                    shellBoots[s.id] ?? null,
                    s.kind.type === "ssh"
                      ? (sshHosts.find((h) => s.kind.type === "ssh" && h.id === s.kind.host_id)
                          ?.alias ?? null)
                      : null,
                  );
                  return <Loader label={t(step.key, step.params)} />;
                })()}
              </div>
            )}
          {/* Agente com turno rodando no painel ativo: o FocusHUD no canto
              de baixo, acima do rodapé; some com a gaveta de Agentes aberta.
              Só com a chave de Configurações ligada (desligada por padrão). */}
          {focusHud &&
            !bare &&
            s.id === activeId &&
            !(drawers.get(s.id)?.open ?? false) &&
            turnElapsedMs(s, 0) !== null &&
            (s.kind.type === "agent" || detected) && (
              <div className="pointer-events-none absolute right-4 bottom-4 z-20">
                <PaneFocusHud
                  session={s}
                  agent={agentBinaryName(
                    s.kind.type === "agent" ? s.kind.runner : detected!.kind,
                  )}
                />
              </div>
            )}
          {wrapNodeTerminal(nodeZoom, <TerminalView
            key={`${s.id}:${paneEpochs.get(s.id) ?? 0}`}
            sessionId={s.id}
            transport={transports[s.id] ?? INITIAL_TRANSPORT}
            remoteNotice={bare ? null : remoteNotice}
            paneCard={
              !bare && !blocked && daemonNote && daemonHost ? (
                <RemoteDaemonNote
                  note={daemonNote}
                  alias={daemonHost.alias}
                  user={daemonHost.username}
                  onAction={(action) => answerDaemonNote(s.id, action)}
                />
              ) : null
            }
            resumeNotice={
              !bare && resumeInvite && s.kind.type === "agent"
                ? { binary: agentBinaryName(s.kind.runner) }
                : null
            }
            onResumeAgent={() =>
              void resumeAgentConversation(s.id)
            }
            onDismissResume={() => dismissResumeInvite(s.id)}
            previousVersion={previousTabs.has(s.id)}
            elsewhere={elsewhereTabs.has(s.id)}
            onEndPrevious={() => endPrevious(s.id)}
            previousError={previousErrors.get(s.id) ?? null}
            onReopenShell={
              s.kind.type === "shell" &&
              !previousTabs.has(s.id) &&
              !elsewhereTabs.has(s.id)
                ? () =>
                    void reopenShellTab(s.id).catch((e) =>
                      toastError(t("shellReopen"), translateError(e, t)),
                    )
                : undefined
            }
            shellResumeNotice={
              !bare &&
              s.kind.type === "shell" &&
              Boolean(s.shell_resume_offer)
            }
            onResumeShell={() => void resumeShellClaude(s.id)}
            onDismissShellResume={() =>
              void dismissShellResumeOffer(s.id).catch(() => {})
            }
            authAlert={
              !bare && runtimeAuthAlerts.has(s.id)
                ? { kind: runtimeAuthAlerts.get(s.id)! }
                : null
            }
            onDismissAuthAlert={() =>
              dismissRuntimeAuthAlert(s.id)
            }
            approvalRequest={bare ? null : (panelRequests.get(s.id) ?? null)}
            onPaste={deliverPaste}
            onSearch={bare ? undefined : () => setSearchOpen(true)}
            readOnly={line?.owns ?? false}
            onReclaimFocus={() => focusLine(s.id)}
            onAltScreen={(alt) =>
              setAltScreens((prev) =>
                prev[s.id] === alt
                  ? prev
                  : { ...prev, [s.id]: alt },
              )
            }
            onSplit={bare ? undefined : (kind) => void splitActive(kind)}
            paneMenu={bare || !paneRect ? null : paneMenuFor(paneRect.pane)}
            visible={bare || paneRect !== null}
            // No nó, selecionar não foca o terminal (ver `NodeTerminal`);
            // no modo foco ele já nasce com o teclado.
            focused={bare ? nodeZoom === undefined : s.id === activeId}
            reattaches={!ptyExitEndsSession(s.kind)}
            connection={
              s.kind.type === "ssh" || daemonHostId ? s.connection : undefined
            }
            connectionFailure={
              s.kind.type === "ssh" || daemonHostId ? s.connection_failure : null
            }
            remoteHost={bare ? null : daemonHostAlias}
            remoteElsewhere={remoteElsewhere.has(s.id)}
            tailnetPresence={(() => {
              if (bare) return null;
              const present = presentIn(tailnetHereList, s.id);
              const first = present[0];
              if (!first) return null;
              const nameOf = (h: { name: string | null }) => h.name ?? t("tailnetDeviceFallback");
              // Todos pelo nome; com mais de um, Derrubar abre "Quem está
              // aqui", que derruba um por um (gate do T7b, C2).
              if (present.length > 1) {
                return {
                  message: t("tailnetPresenceMany", { names: present.map(nameOf).join(", ") }),
                  onDrop: () => setTailnetHereOpen(true),
                };
              }
              const name = nameOf(first);
              return {
                message:
                  first.since !== null
                    ? t("tailnetPresenceSince", { name, time: clockTime(first.since) })
                    : t("tailnetPresence", { name }),
                onDrop: () => dropTailnetDevice(first.device),
              };
            })()}
            remoteEnded={
              daemonHostId
                ? {
                    code:
                      s.status.state === "exited" && s.status.code >= 0
                        ? s.status.code
                        : null,
                    onReopen: () => void openRemoteSession(daemonHostId, null),
                  }
                : null
            }
            remoteGuard={(() => {
              const bar = remoteGuardBar({
                session: s,
                agent: detected
                  ? agentBinaryName(detected.kind)
                  : (s.observed?.agent ?? null),
                dismissed: guardDismissed.get(s.id) ?? new Set(),
                quietHosts: guardQuietHosts,
                seenHosts: guardSeenHosts,
              });
              return bar && daemonHostId
                ? {
                    bar,
                    onGotIt: () =>
                      bar === "hooked"
                        ? seenGuardOn(daemonHostId)
                        : setGuardDismissed((prev) =>
                        new Map(prev).set(
                          s.id,
                          new Set(prev.get(s.id) ?? []).add(bar),
                        ),
                      ),
                    onQuiet: () => quietGuardOn(daemonHostId),
                  }
                : null;
            })()}
            remoteAgentWait={remoteAgentWaitOnDrop(s)}
            remoteInstall={daemonHostId ? s.remote_install : null}
            onOpenSettings={daemonHostId ? openSshSettings : undefined}
            profileLogin={
              s.login_for && s.profile
                ? { name: s.profile.name, onBack: openProfileSettings }
                : null
            }
            agentAccountNotice={(() => {
              const notice = bare ? null : agentAccountNotice(s, accountProfiles ?? [], dismissedHints);
              return notice
                ? {
                    agent:
                      runnerLabel(s.kind) ??
                      (detected ? agentBinaryName(detected.kind) : null) ??
                      s.observed?.agent ??
                      "claude",
                    runsIn: notice.runsIn,
                    folderOf: notice.folderOf,
                    onDismiss: () =>
                      setDismissedHints((prev) => new Set(prev).add(agentHintKey(s.id, notice.folderId))),
                  }
                : null;
            })()}
            profileHint={(() => {
              const cwd = sessionCwds[s.id]?.cwd ?? null;
              const hint = bare ? null : profileHint(s, cwd, accountProfiles ?? [], dismissedHints);
              return hint
                ? {
                    name: hint.name,
                    pinned: s.profile_mode?.mode === "manual",
                    onReopen: () => void switchSessionProfile(s.id, { mode: "auto" }),
                    onDismiss: () =>
                      setDismissedHints((prev) => new Set(prev).add(hintKey(s.id, cwd))),
                  }
                : null;
            })()}
            knownHostsCommand={
              sshHostId ? knownHostsCommandFor(sshHostId) : null
            }
            onReconnect={
              s.kind.type === "ssh" || daemonHostId
                ? () =>
                    void reconnectSsh(s.id).catch((e) =>
                      toastError(
                        t("connectionsActionFailed"),
                        translateError(e, t),
                      ),
                    )
                : undefined
            }
            onEditHost={
              sshHostId ? () => editSshHost(sshHostId) : undefined
            }
            onBroadcastInput={
              broadcastOn && s.kind.type === "ssh"
                ? handleBroadcastInput
                : undefined
            }
            exited={isFinishedStatus(s.status)}
            rect={terminalBox}
            zoom={nodeZoom}
            // No canvas a margem é do invólucro (`wrapNodeTerminal`).
            fullBleed={nodeZoom !== undefined || (altScreens[s.id] ?? false)}
            // Só com a faixa ABERTA. `liveUsed` guarda a última
            // medida e não se apaga quando o comando termina: sem
            // esta guarda o recorte fica valendo para sempre, e o
            // terminal vira uma tira no rodapé assim que a lista
            // deixa de cobri-lo — num split, o painel sem blocos.
            liveUsed={
              blocked && liveOf(s.id) ? liveUsed[s.id] : undefined
            }
            covered={termCovered(blocked, liveOf(s.id))}
            swallowArrows={swallowsArrow({
              running: Boolean(sessionCommands[s.id]?.running),
              lineEcho: lineEcho[s.id] ?? false,
              altScreen: altScreens[s.id] ?? false,
            })}
            bindings={bindings}
            // Quem lê o teclado neste painel é um composer de
            // agente: a sessão gerenciada, ou o agente cru que o
            // probe achou rodando no shell. É o que libera Enter
            // com modificador (quebra de linha; Ctrl+Enter no
            // Claude é o "manda já" da fila).
            agentTui={
              s.kind.type === "agent" ? s.kind.runner : (detected?.kind ?? null)
            }
            onLineHeight={(px) => reportLineHeight(s.id, px)}
            onCellWidth={(px) => reportCellWidth(s.id, px)}
            onLiveRows={
              blocked
                ? (used, total, scrolled) =>
                    reportLiveRows(s.id, used, total, scrolled)
                : undefined
            }
            onFocus={
              bare
                ? () => getTerm(s.id)?.term.focus()
                : paneRect
                ? () => void focusPane(paneRect.pane)
                : undefined
            }
            onExit={() => void refreshSessions()}
          />)}
          {/* Nada de objeto ou arrow montados aqui
              dentro: o corpo do painel é `memo`, e prop com
              identidade nova a cada quadro faz a comparação
              rasa falhar sempre. Ver `SessionBlocks`. */}
          {blocked && (paneRect || bare) && (
            <SessionBlocks
              key={`blocks-${s.id}`}
              {...sessionBlocksData({
                session: s,
                pane: {
                  pane: paneRect?.pane ?? s.id,
                  x: PANE_BOX.left,
                  y: PANE_BOX.top,
                  w: PANE_BOX.width,
                  h: PANE_BOX.height,
                },
                blocks: blocks[s.id],
                // `clear` não abre a faixa: ele não tem saída para
                // mostrar, e meio painel preto que aparece para logo
                // esvaziar tudo é um solavanco em cima de um comando
                // cujo ponto é sumir com as coisas.
                live: liveOf(s.id),
                // A lista cede à faixa só a altura que a saída usa de
                // fato. Sem isto ela larga metade do painel para um
                // terminal que costuma estar em boa parte vazio, e o
                // cartão nasce longe de onde a saída estava.
                used: liveUsed[s.id],
                headerPx: activeHeaderPx[s.id],
                fontSizePx: termFontSize,
                lineHeightPx:
                  termLineHeight[s.id] ?? fallbackLineHeight,
                cellWidthPx:
                  termCellWidth[s.id] ?? fallbackCellWidth,
                cwd: sessionCwds[s.id],
                // O nó é o próprio painel: "Rodar de novo" vai à linha dele.
                active: bare || s.id === activeId,
                command: sessionCommands[s.id]?.command,
                commandStartedAtMs:
                  sessionCommands[s.id]?.started_at_ms,
                runningNote:
                  bare && hostedAgent ? t("orbitTerminalTools") : null,
                marked:
                  blockPick?.session === s.id
                    ? markedBlocks
                    : null,
                copyCombo: formatCombo(bindings.copy),
                sshNote: liveSshNote(sshNotes[s.id], sessionCommands[s.id]),
                sshNoteAlias:
                  sshHosts.find((h) => h.id === sshNotes[s.id]?.host_id)?.alias ?? null,
                swapMark: swapMarks[s.id],
                daemonNote: daemonNote ?? null,
                daemonNoteAlias: daemonHost?.alias ?? null,
                daemonNoteUser: daemonHost?.username ?? null,
                snippetInvite: snippetInvites[s.id] ?? null,
              })}
              onInject={injectInto}
              onFocusPane={bare ? noFocusPane : focusPane}
              onPick={pickerFor(s.id)}
              onClearPick={clearPick}
              onHeaderPx={reportHeaderPx}
              onSshNote={answerSshNote}
              onDaemonNote={answerDaemonNote}
              onSaveSnippet={openSaveSnippet}
              onSnippetInvite={answerSnippetInvite}
            />
          )}
          {/* Gaveta Fila/Agentes, só no pane ATIVO com agente (a sessão de
              agente ou o claude cru que o probe achou no shell): sobe do
              rodapé da janela, onde mora a pílula (GavetaPaneEstreito).
              Recolhida, não desenha nada sobre o pane. Com o Orbit aberto o
              pane segue montado embaixo dele, e a gaveta (portal no body)
              apareceria por cima do canvas. */}
          {!bare &&
            !screenOverTerminal &&
            !orbitOpen &&
            !launchEditing &&
            paneRect &&
            s.id === activeId &&
            hasAgentDrawer(s.kind.type, detected !== null) && (
              <PromptQueue
                session={s}
                footer={footerRef}
                drawer={drawers.get(s.id) ?? null}
                snapshot={subagentsBySession.get(s.id) ?? null}
                approvals={approvals}
                agentName={agentBinaryName(
                  s.kind.type === "agent" ? s.kind.runner : (detected?.kind ?? "claude_code"),
                )}
                orchestratorTitle={
                  s.kind.type === "shell" && detected
                    ? agentBinaryName(detected.kind)
                    : null
                }
                runner={
                  s.kind.type === "agent" ? s.kind.runner : (detected?.kind ?? null)
                }
                selectedSubagent={
                  sideView === `agents:${s.id}`
                    ? (subagentsBySession.get(s.id)?.focused ?? null)
                    : null
                }
                onSelectSubagent={(agentId) => selectSubagent(s.id, agentId)}
              />
            )}
          {!bare && paneRect && swapToasts.has(s.id) && (
            <SshSwapToast
              sessionId={s.id}
              onAdjust={openSshSettings}
              onClose={closeSwapToast}
            />
          )}
        </div>
        {(paneRect || bare) && line?.visible && (
          // Clicar (ou focar) a linha de outro painel passa o
          // foco do CORE para ele antes de qualquer tecla: é o
          // core que decide o painel ativo, e o atalho, a
          // paleta e a caixa de agente seguem essa resposta.
          <div
            className="tyba-pane-line shrink-0"
            ref={
              bare
                ? (el) => {
                    if (el) orbitLineHeights.current[s.id] = el.offsetHeight;
                  }
                : undefined
            }
            onPointerDownCapture={() => {
              if (paneRect && s.id !== activeId) {
                void focusPane(paneRect.pane).catch(() => {});
              }
            }}
            onFocusCapture={() => {
              if (paneRect && s.id !== activeId) {
                void focusPane(paneRect.pane).catch(() => {});
              }
            }}
          >
            {/* `key` só pela sessão: trocar o foco NÃO remonta
                a linha. Texto, caret, linhas pendentes e menu
                de cada painel ficam onde estavam. */}
            <CommandLine
              key={`${s.id}:line`}
              sessionId={s.id}
              cwd={cwdKeyOf(s.id)}
              {...(() => {
                // Perfil na sessão: fixado leva o pino; fixado num perfil
                // removido vale o Padrão, sem etiqueta.
                const view = sessionProfileView(s, accountProfiles);
                return view.kind === "pinned"
                  ? { profile: view.profile, profilePinned: true }
                  : { profile: view.kind === "auto" ? view.profile : null };
              })()}
              program={programName(
                sessionCommands[s.id]?.command,
              )}
              // A branch DESTA sessão, pela mesma regra do
              // chip da barra (sem emprestar de outro repo).
              // SSH fica sem: o snapshot é local.
              branch={(() => {
                if (s.kind.type === "ssh" || s.kind.type === "remote") return null;
                const chip = toolbarBranchChip({
                  session: {
                    id: s.id,
                    worktree: s.worktree?.path ?? null,
                    alive: !isFinishedStatus(s.status),
                    cwd: sessionCwds[s.id]?.canonical ?? null,
                  },
                  workspaceDir: null,
                  snapshots: repoSnapshots,
                });
                return chip?.state === "known"
                  ? chip.label
                  : null;
              })()}
              scope={{
                cwd: cwdKeyOf(s.id),
                repoRoot: s.repo_root ?? null,
              }}
              // No nó só no modo foco (sem zoom): lá ele nasce com o teclado.
              focusOnMount={
                (bare ? nodeZoom === undefined : s.id === activeId) &&
                line.owns
              }
              focusNonce={lineFocusNonces[s.id] ?? 0}
              onYieldFocus={() => getTerm(s.id)?.term.focus()}
              state={line.state}
              boot={shellBoots[s.id] ?? null}
              booting={
                promptModes[s.id] !== true &&
                !isFinishedStatus(s.status) &&
                shellIsBooting(s.kind, shellBoots[s.id])
              }
              broadcasting={
                broadcastOn &&
                s.kind.type === "ssh" &&
                broadcastSet.includes(s.id)
              }
              bootHost={
                s.kind.type === "ssh"
                  ? (sshHosts.find(
                      (h) =>
                        s.kind.type === "ssh" &&
                        h.id === s.kind.host_id,
                    )?.alias ?? null)
                  : null
              }
              inject={injected[s.id] ?? null}
              draft={drafts.current[s.id] ?? ""}
              onDraftChange={rememberDraft}
              pending={pendings.current[s.id]}
              onPendingChange={rememberPending}
              onSnippetAsk={askSnippetSecret}
            />
          </div>
        )}
        {keyboardAgent && (
          <div
            className="flex shrink-0 items-center border-t border-tyba-border px-4 font-mono text-[11px] text-tyba-text-faint"
            style={{ height: orbitLineHeights.current[s.id] }}
          >
            <span className="truncate py-[11px]">
              {t("orbitTerminalAgentKeyboard", { agent: keyboardAgent })}
            </span>
          </div>
        )}
        {bare && !line?.owns && orbitRichInput(s)}
      </div>
    );
  };

  /**
   * A caixa de agente do nó: a mesma regra da grade (`richInputVisibility`),
   * só que por sessão do nó e flutuando sobre o rodapé dele.
   */
  const orbitRichInput = (s: Session) => {
    const shown = richInputVisibility({
      kind: s.kind,
      command: sessionCommands[s.id],
      pref: richInputPref,
      opened: richInputOpened.has(s.id),
      dismissed: richInputDismissed.has(s.id),
    });
    if (!shown) return null;
    return (
      <div className="absolute inset-x-0 bottom-0 z-40 px-4 pb-4">
        <RichInput
          key={s.id}
          sessionId={s.id}
          pref={richInputPref}
          focusNonce={richInputFocusNonce}
          openedExplicitly={richInputOpened.has(s.id)}
          prefill={launchPrefills[s.id] ?? null}
          onFocusChange={(focused) => {
            richInputFocused.current = focused;
          }}
          onClose={() => closeRichInput(s.id)}
        />
      </div>
    );
  };

  // Novo a cada render de propósito: o nó re-renderiza junto com o estado
  // do painel, como os painéis da grade.
  const terminalPaneHost: TerminalPaneHost = {
    render: (id, zoom, hostedAgent) => {
      const s = sessionById.get(id);
      return s ? renderPane(s, null, { zoom, hostedAgent }) : null;
    },
    attach: attachOrbitPane,
    focusInput: focusOrbitInput,
  };

  // As linhas da pergunta ao fechar a janela (Q5): o que cada sessão faz.
  const windowCloseRows: WindowCloseRow[] = (windowCloseAsk?.sessions ?? []).flatMap((id) => {
    const w = layout.workspaces.find((x) => x.id === id);
    if (!w) return [];
    const dir = workspaceCwd(w) ?? w.repo_root;
    const name = w.name_locked ? w.name : dir ? basename(dir) : w.name;
    const agent = workspaceAgentNameOf(w);
    const status = workspaceAgentStatus(w);
    const dot = workspaceDotOf(w);
    const sshHost = workspaceSshHost(w);
    const note = agent
      ? status
        ? `${agent} · ${t(status.visual.labelKey).toLowerCase()}`
        : agent
      : sshHost
        ? `SSH · ${sshHost}`
        : `shell · ${dir ? compactPath(dir) : "~"}`;
    const state: WindowCloseRow["state"] =
      dot === "attention"
        ? "waiting"
        : dot === "running" || status?.session.status.state === "running"
          ? "working"
          : "idle";
    return [{ id, name, state, note }];
  });
  const answerWindowClose = (answer: WindowCloseAnswer) => {
    const plan = windowCloseAsk;
    setWindowCloseAsk(null);
    if (!plan || answer === "cancel") return;
    const target = plan.targets[0];
    if (answer === "move" && !target) return;
    void closeWindow(
      plan.id,
      answer === "move" ? { kind: "move", to: target.id } : { kind: "kill" },
    ).catch((error) => toastError(t("windowCloseFailed"), error));
  };

  // As abas, os ícones do painel e a lateral seguem à vista ao lado do editor
  // de launch config, mas mexeriam na grade atrás dele: apagados e sem clique,
  // arrasto nem foco. Com o Orbit por cima o cabeçalho é dele.
  const behindLaunchEditor = launchEditing && !orbitOpen;
  const behindLaunchClass = behindLaunchEditor ? " opacity-50" : "";

  return (
    <TooltipProvider delayDuration={400}>
      <ErrorBoundary region="notificações">
        <ToastHost />
        <ConfirmHost />
        {windowCloseAsk && windowCloseAsk.targets.length > 0 && (
          <WindowCloseDialog
            name={windowView?.name ?? ""}
            rows={windowCloseRows}
            target={windowCloseAsk.targets[0].name}
            onAnswer={answerWindowClose}
          />
        )}
        {remoteCloseAsk && (
          <RemoteCloseDialog
            name={remoteCloseAsk.name}
            host={remoteCloseAsk.host}
            onAnswer={remoteCloseAsk.resolve}
          />
        )}
        <HandoffSheet onOpened={adoptHandoffSession} />
        <UpdateToast
          view={updateToastView(update, updateInstall)}
          onDismiss={(version) => {
            if (!update) return;
            void updateDismiss(version).catch(() => {});
            setUpdate({ ...update, dismissed: true });
          }}
          onRestart={() =>
            updateInstallAndRestart().catch((e) => {
              toastError(t("updateInstallFailed"), e);
            })
          }
        />
        <NotificationToaster
          sessions={sessions}
          activeSessionId={activeId}
          agentReadyWarnings={agentReadyWarnings}
          hiddenApprovalIds={approvalHiddenIds}
          viewportRightPx={
            agentsSideNarrow && !agentsBelow
              ? narrowPanelWidth(renderSideView, agentsWidth) + 16
              : undefined
          }
          onDismissAgentReady={(sessionId) =>
            setAgentReadyWarnings((prev) => {
              const next = { ...prev };
              delete next[sessionId];
              return next;
            })
          }
          onGoToSession={focusSessionOrNode}
          typedAgentSessions={typedAgentSessions}
          sessionLabel={(id) => {
            // O nome que a barra lateral mostra para a sessão, não o do
            // shell ("zsh"): é por ele que o dono acha de onde veio o aviso.
            const location = findSessionLocation(layout.workspaces, id);
            const w = layout.workspaces.find(
              (ws) => ws.id === location?.workspaceId,
            );
            if (!w) return null;
            if (w.name_locked) return w.name;
            const dir = workspaceCwd(w) ?? w.repo_root;
            return dir ? basename(dir) : w.name;
          }}
        />
      </ErrorBoundary>
      <CommandPalette
        open={paletteOpen}
        onOpenChange={setPaletteOpen}
        mode={paletteMode}
        onModeChange={setPaletteMode}
        modes={paletteModes}
        searchFiles={searchFilesForPalette}
        onOpenFile={openFileFromFinder}
        workspaces={layout.workspaces}
        activeWorkspace={layout.active_workspace}
        windowOf={(id) => otherWindowName(windowView, id)}
        onRenameWindow={isSeparate(windowView) ? () => setRenamingWindow(true) : undefined}
        bindings={bindings}
        theme={theme}
        onChangeTheme={changeTheme}
        onNewSession={launchBlocks("newSession") ? undefined : () => openNewSession()}
        onNewWorktreeSession={launchBlocks("newWorktreeSession") ? undefined : () => openNewSession(true)}
        onNewTab={() => runAction("newTab")}
        onCloseActive={() => runAction("closePane")}
        onOpenSettings={() => void openViewTab("settings").catch(() => {})}
        onOpenAgentsBoard={
          launchBlocks("openScreen")
            ? undefined
            : () => void openViewTab("agent-board").catch(() => {})
        }
        onOpenStats={launchBlocks("openScreen") ? undefined : () => void openViewTab("stats").catch(() => {})}
        onTogglePanel={toggleSidebar}
        onOpenFiles={
          launchBlocks("files")
            ? undefined
            : () => {
                if (fileSessionId) void openFilesPanel(fileSessionId).catch(() => {});
              }
        }
        onOpenServices={
          launchBlocks("openScreen")
            ? undefined
            : () => {
                if (fileSessionId) void openServicesPanel(fileSessionId).catch(() => {});
              }
        }
        onOpenGitHistory={
          activeId && activeGitStatus && !launchBlocks("openScreen")
            ? () => void openHistoryTab(activeId).catch(() => {})
            : undefined
        }
        onGoToWorkspace={(id) => void activateWorkspace(id)}
        launchConfigs={launchConfigs}
        onApplyLaunchConfig={
          launchBlocks("applyLaunchConfig") ? undefined : applyLaunchConfigById
        }
        onNewLaunchConfig={launchBlocks("newLaunchConfig") ? undefined : newLaunchConfig}
        onSaveWorkspaceAsLaunchConfig={
          launchBlocks("newLaunchConfig") ? undefined : saveWorkspaceAsLaunchConfig
        }
        historyScope={historyScope}
        onPickHistory={injectIntoActive}
        onSaveHistorySnippet={saveHistorySnippet}
        onPickSnippet={launchBlocks("insertLine") ? undefined : pickSnippet}
        handoff={launchBlocks("handoff") ? undefined : paletteHandoff}
        onOpenRemote={
          launchBlocks("openRemote")
            ? undefined
            : (hostId, id) => void openRemoteSession(hostId, id)
        }
        hereIds={hereSessionIds}
      />
      <HostFormDialog
        state={hostEditor}
        groups={hostGroups}
        onClose={() => setHostEditor(null)}
        onSaved={(saved) => {
          // "Cadastrar e abrir integrado": gravou, conecta.
          if (hostEditor?.mode === "create" && hostEditor.connect) void connectToHost(saved);
          setHostEditor(null);
          setSshHosts((prev) => prev.map((h) => (h.id === saved.id ? saved : h)));
        }}
      />
      <PermissionsInvite version={version} />
      <PasteConfirmDialog
        text={pastePrompt?.text ?? null}
        onCancel={() => setPastePrompt(null)}
        onConfirm={confirmPaste}
      />
      {snippetAsk && (
        <SnippetSecretDialog
          ask={snippetAsk.ask}
          sessionId={snippetAsk.sessionId}
          line={snippetAsk.line}
          onCancel={() => setSnippetAsk(null)}
          onDone={() => {
            snippetAsk.done?.();
            setSnippetAsk(null);
          }}
        />
      )}
      {saveSnippetFor && (
        <SaveSnippetDialog
          command={saveSnippetFor.command}
          sessionId={saveSnippetFor.sessionId}
          paletteCombo={formatCombo(bindings.paletteSnippets)}
          onClose={closeSaveSnippet}
          onSaved={() => {
            const sessionId = saveSnippetFor.sessionId;
            if (sessionId) dropSnippetInvite(sessionId);
          }}
        />
      )}
      {snippetPrompt && (
        <SnippetArgsDialog
          snippet={snippetPrompt.snippet}
          placeholders={snippetPrompt.placeholders}
          onCancel={() => setSnippetPrompt(null)}
          onConfirm={confirmSnippet}
        />
      )}
      <HostPicker
        open={hostPickerOpen}
        onOpenChange={setHostPickerOpen}
        onPick={(host) => void connectToHost(host)}
      />
      <BroadcastConfirmDialog
        open={broadcastAsk !== null}
        command={broadcastAsk ?? ""}
        targets={broadcastSet.length}
        onConfirm={() => void submitBroadcast(true).catch(() => {})}
        onCancel={() => {
          broadcastPending.current = null;
          setBroadcastAsk(null);
        }}
      />
      <NewSessionPrompt
        onConnectHost={(host) => void connectToHost(host)}
        onOpenRemote={(hostId, id) => void openRemoteSession(hostId, id)}
        hereIds={hereSessionIds}
        onOpenOrbit={() => {
          (document.activeElement as HTMLElement | null)?.blur();
          setOrbitOpen(true);
        }}
        open={newSessionOpen}
        onOpenChange={(open) => {
          setNewSessionOpen(open);
          if (open) setNewSessionIsolate(worktreeDefault);
          if (!open) setPendingGroup(null);
        }}
        isolate={newSessionIsolate}
        onIsolateChange={setNewSessionIsolate}
        onCreate={(cwd, name, isolate, shell, profileMode) => {
          if (isolate && cwd) {
            setWorktreeProfileMode(profileMode);
            setWorktreeDir(cwd);
            return;
          }
          void newSession(cwd, name, pendingGroup, undefined, shell ?? undefined, profileMode);
        }}
      />
      <WorktreeCreateDialog
        dir={worktreeDir}
        onClose={() => {
          setWorktreeDir(null);
          setWorktreeProfileMode(undefined);
          setPendingGroup(null);
        }}
        onCreate={async (task, agent) => {
          const dir = worktreeDir;
          if (dir) {
            if (agent) {
              await newAgentSession(
                dir,
                task,
                pendingGroup,
                agent.prompt,
                agent.runner,
                worktreeProfileMode,
              );
            } else {
              await newSession(dir, task, pendingGroup, task, undefined, worktreeProfileMode);
            }
          }
          setWorktreeDir(null);
          setWorktreeProfileMode(undefined);
          setPendingGroup(null);
        }}
      />
      <PromptDialog
        open={prompt !== null}
        onOpenChange={(o) => {
          if (!o) setPrompt(null);
        }}
        title={prompt?.kind === "group" ? t("groupSession") : t("renameSession")}
        placeholder={
          prompt?.kind === "group" ? t("groupPlaceholder") : undefined
        }
        initial={
          prompt?.kind === "group"
            ? (prompt.ws.group ?? "")
            : (prompt?.ws.name ?? "")
        }
        maxLength={prompt?.kind === "rename" ? 512 : undefined}
        onSubmit={(value) => {
          if (!prompt) return;
          if (prompt.kind === "rename") {
            if (value) void renameWorkspace(prompt.ws.id, value);
          } else {
            void setWorkspaceGroup(prompt.ws.id, value || null);
          }
          setPrompt(null);
        }}
      />
      <PromptDialog
        open={renamingWindow && windowView !== null}
        onOpenChange={(o) => {
          if (!o) setRenamingWindow(false);
        }}
        title={t("renameWindowTitle")}
        placeholder={t("renameWindowPlaceholder")}
        initial={windowView?.name ?? ""}
        maxLength={64}
        onSubmit={(value) => {
          setRenamingWindow(false);
          if (!windowView) return;
          // Em branco volta ao "Janela N" (o core decide).
          void renameWindow(windowView.id, value).catch((error) =>
            toastError(t("windowRenameFailed"), error),
          );
        }}
      />
      <div className="tyba-aurora flex h-screen flex-col text-tyba-text">
        <WindowResizeEdges />
        <div className="tyba-window">
        <header
          data-tauri-drag-region
          // Build de dev: listras diagonais no header, como os apps do GNOME em
          // desenvolvimento, para nunca confundir com o app instalado. O build
          // de release não tem `import.meta.env.DEV`.
          style={DEV_HEADER_STYLE}
          // Barra B do quadro PropostaClaro: seção de vidro na largura toda,
          // semáforos, marca, migalha, branch e, à direita, os ícones do painel.
          // Os semáforos nativos ficam dentro dela (`trafficLightPosition`,
          // centrado nos 52px do `.hd` do quadro Header, em todo tema).
          className={`tyba-section tyba-mk-glass tyba-bar flex h-[52px] shrink-0 items-center gap-2.5 pr-2.5 ${
            IS_MAC ? "pl-[84px]" : "pl-2.5"
          }`}
        >
          {/* Só o wordmark, como no quadro Header. Sem eventos: o clique cai no header, que
              arrasta a janela. */}
          {/* Quadro Header: wordmark 14/700 e o fio de 1×20 a 10px, no claro
              (`--tyba-mk-hd-*`); os outros temas ficam no 600 e no 1×18 a 12px. */}
          <span className="pointer-events-none flex shrink-0 items-center gap-[var(--tyba-mk-hd-gap,12px)]">
            <span className="font-sans text-[14px] [font-weight:var(--tyba-mk-wordmark-weight,600)] tracking-[0.02em] text-tyba-text">
              TYBA
            </span>
            {headerName && (
              // Item 21 (Q2): o nome da janela ao lado da marca, só com 2+
              // janelas. Duplo clique renomeia (Q3).
              <span
                className="pointer-events-auto cursor-default select-none font-sans text-[13px] font-medium text-tyba-text-faint"
                onDoubleClick={() => setRenamingWindow(true)}
              >
                {headerName}
              </span>
            )}
            <span aria-hidden className="h-[var(--tyba-mk-hd-sep,18px)] w-px bg-[var(--tyba-mk-glass-line,var(--tyba-border))]" />
          </span>

          <nav
            aria-label={t("breadcrumb")}
            {...inertWhen(behindLaunchEditor)}
            className={`flex min-w-0 items-center gap-[var(--tyba-mk-hd-gap,8px)] text-[13px] font-medium text-tyba-text-faint${behindLaunchClass}`}
          >
            {/* O modo atual (Terminal ou Workspace/Orbit). Quem troca de modo é
                a lateral — o item Workspace (dono, 2026-11-02); clicar aqui no
                Workspace volta ao Terminal. */}
            <button
              onClick={() => {
                if (!orbitOpen) return;
                setOrbitOpen(false);
                setMachineScreen(null);
              }}
              // Pílula de modo do quadro Header: branca, fio fino, ícone azul.
              className="flex h-[30px] shrink-0 items-center gap-2 whitespace-nowrap rounded-full border border-[var(--tyba-line)] bg-tyba-raised px-3 text-[13px] font-semibold text-tyba-text"
            >
              {/* Na tinta do texto, como sai renderizado o quadro Header. */}
              {orbitOpen ? <OrbitIcon size={15} /> : <CaretRight size={15} />}
              {orbitOpen ? t("orbitView") : t("terminalView")}
            </button>
            {/* Com as abas na barra, o nome da sessão sai da migalha: ele
                repetia a pasta da aba, e o caminho já está no campo de
                comando (dono, 2026-11-02). */}
            {!orbitOpen && activeWorkspace && !tabsInBar && (
              <>
                <span aria-hidden>/</span>
                <span className="truncate">{activeWorkspaceName}</span>
              </>
            )}
            {/* Opção G: as abas moram na migalha, no lugar do título da
                sessão — a faixa de abas saiu e o terminal ganhou a altura. */}
            {orbitOpen ? null : tabsInBar && activeWorkspace ? (
              <>
                <span aria-hidden>/</span>
                <TabBar
                  visited={tailnetVisited}
                  trailing={
                    <TailnetHerePill
                      present={tailnetPresent}
                      onDrop={dropTailnetDevice}
                      open={tailnetHereOpen}
                      onOpenChange={setTailnetHereOpen}
                    />
                  }
                  hostColors={hostColors}
                  onDetach={(id) => void detachRemote(id)}
                  profiles={accountProfiles}
                  onPickProfile={(id, mode) => void switchSessionProfile(id, mode)}
                  onManageProfiles={openProfileSettings}
                  tabs={activeWorkspace.tabs}
                  activeTab={activeWorkspace.active_tab}
                  sessions={sessions}
                  cwds={sessionCwds}
                  onActivate={(id) => void activateTab(id)}
                  onClose={(id) => void closeTabAndRefresh(id)}
                  onNew={() => void newTab()}
                  onRestoreZoom={toggleZoomOf}
                  zoomCombo={formatCombo(bindings.paneZoom)}
                  agentOf={(sid) => {
                    // A mesma regra do cabeçalho do pane (`paneAgent`).
                    const s = sessionById.get(sid);
                    if (!s) return null;
                    const detected = detectedBySession.get(sid) ?? null;
                    const command = sessionCommands[sid]?.running
                      ? (sessionCommands[sid]?.command ?? null)
                      : null;
                    return (
                      runnerLabel(s.kind) ??
                      (detected ? agentBinaryName(detected.kind) : null) ??
                      agentFromCommand(command)
                    );
                  }}
                />
              </>
            ) : (
              activeSession && (
                <>
                  <span aria-hidden>/</span>
                  <b className="truncate font-medium text-tyba-text">
                    {activeSession.title}
                  </b>
                </>
              )
            )}
          </nav>
          {activeChips.branch?.state === "known" && (
            <span className="flex h-6 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full bg-[var(--tyba-brand-soft,var(--tyba-blue-tint))] px-2.5 text-[12px] font-semibold text-tyba-blue">
              <span aria-hidden className="size-1.5 rounded-full bg-current" />
              {activeChips.branch.label}
            </span>
          )}

          <div className="h-full flex-1" data-tauri-drag-region />

          {/* Ícones do painel lateral: soltos na barra (opção G). No claro,
              a 4px um do outro, como no quadro Header. */}
          <div
            {...inertWhen(behindLaunchEditor)}
            className={`flex items-center gap-[var(--tyba-mk-hd-icons-gap,2px)]${behindLaunchClass}`}
          >
            {orbitOpen ? (
              // No Orbit não há sessão à vista: Serviços abre a tela da
              // máquina por cima dele (os túneis são uma seção dela); o que
              // depende de sessão fica desabilitado dizendo onde funciona, em
              // vez de não fazer nada. A ordem é a do terminal (quadro Header:
              // relógio, Docker, plugue, Git e pasta).
              <>
                {ORBIT_HEADER_PANELS.filter((kind) => kind !== "docker" || showContainers).map(
                  (kind) =>
                    kind === "services" ? (
                      <IconAction
                        key={kind}
                        label={t("servicesTitle")}
                        onClick={() => setMachineScreen("ports")}
                      >
                        <Plug size={18} />
                      </IconAction>
                    ) : (
                      <IconAction
                        key={kind}
                        disabled
                        label={t("openInTerminalHint", {
                          what: panelAriaLabel(
                            kind,
                            { ...panelIndicatorInput, gitChanged: null },
                            t,
                          ),
                        })}
                      >
                        <HeaderPanelIcon kind={kind} />
                      </IconAction>
                    ),
                )}
                <IconAction disabled label={t("openInTerminalHint", { what: t("filesPanel") })}>
                  <FolderSimple size={18} />
                </IconAction>
              </>
            ) : (
            <>
            <SidePanelBar
              tabs={panelTabs}
              lit={
                activeContent?.kind === "session-diff"
                  ? "diff"
                  : litPanel(sideView, fileSessionId)
              }
              onClick={onPanelClick}
              onEscape={() => {
                if (activeWorkspace) {
                  void closeSideView(activeWorkspace.id).catch(() => {});
                }
              }}
            />

            <ErrorBoundary region="forge">
              <ForgePanel
                sessionId={activeId}
                repoRoot={activeGitStatus?.root ?? null}
              />
            </ErrorBoundary>

            {/* A pasta do header abre a tela de Arquivos da sessão (pedido do dono,
                2026-10-14); "Abrir pasta do projeto" fica no menu, na paleta e no
                atalho. */}
            {fileSessionId && (
              <IconAction
                label={t("filesPanel")}
                shortcut={bindings.files}
                // Alterna (dono, 2026-11-19): com Arquivos aberto, o mesmo
                // ícone fecha a tela.
                onClick={() => {
                  if (filesTarget && activeWorkspace) {
                    void closeSideView(activeWorkspace.id).catch(() => {});
                  } else {
                    void openFilesPanel(fileSessionId).catch(() => {});
                  }
                }}
              >
                <FolderSimple size={18} />
              </IconAction>
            )}
            </>
            )}
          </div>

          {/* Fixos no header (dono, 2026-11-19): só o Inbox e o avatar. As
              Configurações moram no menu do avatar; a barra lateral fica com
              Nova sessão, Orbit, SSH, Sessões e Agentes. */}
          <div className="flex items-center gap-1 pl-1">
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  variant="ghost"
                  size="icon"
                  onClick={() => setInboxOpen((o) => !o)}
                  aria-label={inboxBadge > 0 ? t("notifAria", { count: inboxBadge }) : t("inbox")}
                  aria-pressed={inboxOpen}
                  className={`relative size-[34px] rounded-[10px] text-tyba-text-muted hover:text-tyba-text ${
                    inboxOpen ? "tyba-icon-on" : ""
                  }`}
                >
                  <Tray size={18} />
                  {inboxBadge > 0 && (
                    <span className="absolute -right-0.5 -top-0.5 grid h-4 min-w-4 place-items-center rounded-full bg-tyba-amber-fill px-1 text-[10px] font-bold text-[var(--tyba-on-spark,color-mix(in_srgb,var(--tyba-amber-fill)_16%,black))]">
                      {inboxBadge > 9 ? "9+" : inboxBadge}
                    </span>
                  )}
                </Button>
              </TooltipTrigger>
              <TooltipContent side="bottom">{t("inbox")}</TooltipContent>
            </Tooltip>
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button
                  aria-label={t("accountMenu")}
                  className="grid size-[30px] place-items-center rounded-full bg-tyba-blue-tint text-[12px] font-bold text-tyba-blue outline-none focus-visible:[box-shadow:var(--tyba-focus-ring)]"
                >
                  {(accountName.trim()[0] ?? "?").toUpperCase()}
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="w-[220px]">
                {accountName.trim() && (
                  <div className="px-2 py-1.5 text-[13px] font-semibold text-tyba-text">{accountName.trim()}</div>
                )}
                <DropdownMenuItem onSelect={() => void openViewTab("settings").catch(() => {})}>
                  <GearSix size={16} />
                  <span className="flex-1">{t("settings")}</span>
                  <span className="text-[12px] text-tyba-text-faint">{formatCombo(bindings.settings)}</span>
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          </div>

          <WindowControls />
        </header>

        <div className="relative flex min-h-0 flex-1">
          {/* Orbit em tela cheia, sem a barra de sessões. Fica por cima em
              vez de desmontar a área: os terminais seguem vivos embaixo. */}
          {orbitOpen && (
            <div className="absolute inset-0 z-40 flex">
              <ErrorBoundary region="orbit">
                <TerminalPaneContext.Provider value={terminalPaneHost}>
                  <OrbitScreen
                    focusSession={orbitFocus}
                    approvals={approvals}
                    onCardApprovals={setNodeCardIds}
                    covered={machineScreen !== null}
                    sessions={sessions}
                    onBackToTerminal={() => {
                      setMachineScreen(null);
                      setOrbitOpen(false);
                    }}
                  />
                </TerminalPaneContext.Provider>
              </ErrorBoundary>
              {machineScreen && (
                <ServicesScreen
                  key={machineScreen}
                  session={null}
                  workspaceId={null}
                  state={{ section: machineScreen, only_mine: false, selected: null }}
                  hostAlias={null}
                  sshTunnels={machineTunnels}
                  exiting={false}
                  labelOf={(id) => {
                    const loc = findSessionLocation(layout.workspaces, id);
                    const ws = loc && layout.workspaces.find((w) => w.id === loc.workspaceId);
                    return ws?.name ?? sessionById.get(id)?.title ?? null;
                  }}
                  onFocusSession={focusSessionOrNode}
                  onClose={() => setMachineScreen(null)}
                />
              )}
            </div>
          )}
          <>
            {sidebar !== "hidden" && !orbitOpen && (
              <>
                <aside
                  // Barra lateral do quadro Sidebar (aprovada em 2026-11-15):
                  // busca, Nova sessão/Orbit/Conexões SSH, Sessões por grupo,
                  // Agentes em cartões e, no pé, Inbox e Configurações.
                  {...inertWhen(behindLaunchEditor)}
                  className={`tyba-section tyba-mk-sidebar tyba-sidebar-in flex shrink-0 flex-col overflow-hidden${behindLaunchClass}`}
                  style={{
                    width: sidebar === "open" ? sidebarWidth : SIDEBAR_WIDTH[sidebar],
                  }}
                >
                  {/* A busca é o Input do Muriki com ícone (quadro Sidebar). */}
                  {open && (
                    <Input
                      icon={<MagnifyingGlass size={18} />}
                      value={sessionQuery}
                      onChange={(e) => setSessionQuery(e.target.value)}
                      placeholder={t("searchSessions")}
                      aria-label={t("searchSessions")}
                      trail={renderFilterMenu()}
                      className="mx-3 mt-3 w-auto shrink-0 pr-1.5"
                    />
                  )}
                  {/* Só o filtro aceso vira chip sob a busca (quadro
                      SidebarFiltrosV2, F1). */}
                  {open && activeFilters > 0 && (
                    <div className="mx-3 flex shrink-0 flex-wrap gap-1.5 px-0.5 pt-2">
                      {SESSION_FILTER_KEYS.map(renderActiveFilterChip)}
                    </div>
                  )}
                  <div className={`flex shrink-0 flex-col gap-0.5 ${open ? "mt-1.5 px-3" : "mt-2 px-1"}`}>
                    <SidebarItem
                      open={open}
                      icon={<Plus size={18} />}
                      label={t("newSession")}
                      kbd={formatCombo(bindings.newSession)}
                      onClick={() => openNewSession()}
                    />
                    {/* Um item só para o Orbit (dono, 2026-11-02: "a lateral não
                        pode estar poluída"); aceso enquanto ele está aberto. */}
                    <SidebarItem
                      open={open}
                      active={orbitOpen}
                      icon={<OrbitIcon size={18} />}
                      label={t("orbitView")}
                      kbd={formatCombo(bindings.toggleOrbit)}
                      onClick={() => {
                        // Indo para o Orbit, o terminal de baixo não fica com
                        // o foco: as teclas cairiam num xterm escondido.
                        if (!orbitOpen) (document.activeElement as HTMLElement | null)?.blur();
                        setMachineScreen(null);
                        setOrbitOpen((o) => !o);
                      }}
                    />
                    <SidebarItem
                      open={open}
                      active={activeTab?.view === "connections"}
                      icon={<Rows size={18} />}
                      label={t("connectionsTitle")}
                      onClick={() => void openViewTab("connections").catch(() => {})}
                    />
                  </div>
                  {/* Sessões e Agentes são duas áreas fixas (dono, 2026-11-19):
                      cada uma com o seu título, o seu espaço e a sua rolagem,
                      separadas por uma linha. "Sessões" aparece mesmo vazia,
                      e toda sessão nova abre dentro dela. */}
                  {/* Com filtro, a contagem toma o lugar do título (quadro
                      SidebarFiltros F2/F3); "Limpar filtros" com dois ou mais. */}
                  {open && activeFilters > 0 ? (
                    <div className="mx-3 flex shrink-0 items-center justify-between px-3 pb-1.5 pt-4 text-[11.5px] leading-4 text-tyba-text-faint">
                      <span>
                        {t("sessionFilterCount", {
                          shown: visibleRowCount,
                          count: searchedRows.length,
                        })}
                      </span>
                      {activeFilters > 1 && (
                        <button
                          onClick={() => setSessionFilters({})}
                          className="font-semibold text-tyba-blue hover:underline"
                        >
                          {t("sessionFilterClear")}
                        </button>
                      )}
                    </div>
                  ) : open ? (
                    <span className="mx-3 shrink-0 px-3 pb-1.5 pt-4 text-[11px] font-semibold uppercase tracking-[0.04em] text-tyba-text-faint">
                      {t("sessionsTitle")}
                    </span>
                  ) : null}
                  <SidebarScroll
                    as="nav"
                    className={`min-h-[96px] flex-[3] ${open ? "" : "mt-2"}`}
                    scrollClassName={`flex flex-col pb-2 ${open ? "px-3" : "gap-0.5 px-1"}`}
                    showFilete={open}
                  >
                    {/* Vazia, a caixa tracejada do quadro SidebarVazia (`.vz`). */}
                    {open && visibleGroups.length === 0 && (
                      <div className="tyba-vz mx-1 mb-1 mt-0.5 flex flex-col gap-1 rounded-[12px] px-3 py-3.5 text-[12px] leading-[17px] text-tyba-text-muted">
                        <b className="text-[12.5px] font-semibold text-tyba-text">
                          {activeFilters > 0
                            ? t("sessionFilterEmpty")
                            : sessionQuery.trim()
                              ? t("sessionSearchEmpty")
                              : t("sidebarNoSessions")}
                        </b>
                        {activeFilters > 0 ? (
                          <button
                            onClick={() => setSessionFilters({})}
                            className="self-start font-semibold text-tyba-blue hover:underline"
                          >
                            {t("sessionFilterClear")}
                          </button>
                        ) : (
                          !sessionQuery.trim() && <span>{t("sidebarNoSessionsHint")}</span>
                        )}
                      </div>
                    )}
                    {/* O trilho não mostra busca, filtro nem chip: filtrado,
                        esconderia sessões sem sinal nenhum. Ele lista todas. */}
                    {(open ? visibleGroups : sidebarGroups).map((g) => {
                      // Fechada, a lateral é o trilho: só os ícones.
                      if (!open) return g.list.map(renderWorkspace);
                      const collapsed = !!collapsedGroups[g.key];
                      const dots = g.list.map(workspaceDotOf);
                      const live =
                        (g.kind === "ssh" || g.kind === "tailnet") &&
                        g.list.some((w) =>
                          w.tabs.some((tab) =>
                            (tab.root ? leafSessions(tab.root) : []).some(
                              (sid) => sessionById.get(sid)?.connection === "live",
                            ),
                          ),
                        );
                      const groupDot = dots.includes("attention")
                        ? SESSION_DOT_CLASS.attention
                        : dots.includes("running")
                          ? SESSION_DOT_CLASS.running
                          : live
                            ? "bg-tyba-green-fill"
                            : "bg-tyba-text-faint";
                      const header = (
                        <div className="mt-1.5 flex h-[26px] items-center gap-2 px-3 text-[12px] font-semibold text-tyba-text-muted">
                          <button
                            aria-label={g.kind === "local" ? t("sidebarThisComputer") : g.label}
                            aria-expanded={!collapsed}
                            onClick={() =>
                              setCollapsedGroups((prev) => ({
                                ...prev,
                                [g.key]: !prev[g.key],
                              }))
                            }
                            className="flex min-w-0 flex-1 items-center gap-2 transition-colors hover:text-tyba-text"
                          >
                            {g.kind === "local" ? (
                              <Monitor size={15} className="shrink-0" />
                            ) : g.kind === "ssh" || g.kind === "tailnet" ? (
                              <HardDrives size={15} className="shrink-0" />
                            ) : (
                              <span
                                aria-hidden
                                className={`size-2 shrink-0 rounded-[3px] ${g.color ? "" : "bg-tyba-text-faint"}`}
                                style={g.color ? { background: colorFill(g.color) } : undefined}
                              />
                            )}
                            <span className="min-w-0 flex-1 truncate text-left">
                              {g.kind === "local" ? t("sidebarThisComputer") : g.label}
                            </span>
                          </button>
                          <Tooltip>
                            <TooltipTrigger asChild>
                              <button
                                aria-label={t("addToGroup")}
                                onClick={() => {
                                  if (g.kind === "local") openNewSession();
                                  else if (g.kind === "ssh" && g.host) void connectToHost(g.host);
                                  else if (g.kind === "tailnet" && g.device)
                                    void newTailnetWorkspace(g.device, g.label);
                                  else newSessionInGroup(g.label);
                                }}
                                className="text-[15px] font-medium leading-none text-tyba-text-faint transition-colors hover:text-tyba-text"
                              >
                                +
                              </button>
                            </TooltipTrigger>
                            <TooltipContent side="bottom">{t("addToGroup")}</TooltipContent>
                          </Tooltip>
                          <span aria-hidden className={`size-[7px] shrink-0 rounded-full ${groupDot}`} />
                          <button
                            aria-hidden
                            tabIndex={-1}
                            onClick={() =>
                              setCollapsedGroups((prev) => ({
                                ...prev,
                                [g.key]: !prev[g.key],
                              }))
                            }
                            // A seta na tinta do título (`.gh2`), não apagada.
                            className="transition-colors hover:text-tyba-text"
                          >
                            {collapsed ? <CaretRight size={13} /> : <CaretDown size={13} />}
                          </button>
                        </div>
                      );
                      if (collapsed) return <div key={g.key}>{header}</div>;
                      // Grupo aberto: o contorno fino em volta (referência: herdr).
                      return (
                        <div
                          key={g.key}
                          className="mx-0.5 mb-1.5 mt-1 flex flex-col gap-[3px] rounded-[12px] bg-tyba-raised/35 px-2 pb-2 pt-1 shadow-[inset_0_0_0_1px_var(--tyba-line)]"
                        >
                          {header}
                          {/* Arrastar reordena dentro do grupo; a ordem é do core. */}
                          <SortableSessions
                            ids={g.list.map((w) => w.id)}
                            onMove={(m) => moveWorkspace(m.id, m.anchor, m.after)}
                            render={(id) => {
                              const w = g.list.find((x) => x.id === id);
                              return w ? renderWorkspace(w) : null;
                            }}
                          />
                        </div>
                      );
                    })}
                  </SidebarScroll>
                  <div
                    className={`flex min-h-[96px] flex-[2] flex-col shadow-[inset_0_1px_0_var(--tyba-line)] ${
                      open ? "mx-3" : "mx-1"
                    }`}
                  >
                    {/* Agentes (quadro): o rótulo com o badge de quem espera é
                        a entrada da fila; embaixo, um cartão por agente. */}
                    {open ? (
                      <button
                        onClick={() => void toggleAgentQueue().catch(() => {})}
                        aria-label={t("agentsQueue")}
                        aria-pressed={agentQueueOpen}
                        className={`flex items-center px-3 pb-1.5 pt-4 text-[11px] font-semibold uppercase tracking-[0.04em] transition-colors hover:text-tyba-text ${
                          agentQueueOpen ? "text-tyba-blue" : "text-tyba-text-faint"
                        }`}
                      >
                        {t("agentsQueue")}
                        {(approvals.length > 0 || agentsWaiting > 0) && (
                          <span
                            title={
                              approvals.length > 0
                                ? t("agentsApprovals", { count: approvals.length })
                                : undefined
                            }
                            className="ml-auto flex"
                          >
                            <SidebarBadge count={approvals.length > 0 ? approvals.length : agentsWaiting} />
                          </span>
                        )}
                      </button>
                    ) : (
                      <div className="mt-2">
                        <SidebarItem
                          open={false}
                          active={agentQueueOpen}
                          icon={<RobotIcon size={18} />}
                          label={t("agentsQueue")}
                          badge={approvals.length > 0 ? approvals.length : agentsWaiting}
                          onClick={() => void toggleAgentQueue().catch(() => {})}
                        />
                      </div>
                    )}
                    {/* O filete fica na calha, fora da caixa (por isso ela não
                        corta o que transborda): encostado, ele repetiria o
                        defeito da barra colada nos cartões. */}
                    <SidebarScroll
                      className="min-h-0 flex-1"
                      scrollClassName="pb-2"
                      fileteClassName="-right-[7px]"
                      showFilete={open}
                    >
                      <AgentsSidebar
                        rows={agentRows}
                        open={open}
                        subagents={subagentsBySession}
                        windowOf={(id) => otherWindowName(windowView, id)}
                        onSelect={(sessionId, place) => {
                          jumpToAgent(sessionId, place);
                        }}
                        onSelectSubagent={openSubagentFromSidebar}
                      />
                    </SidebarScroll>
                  </div>
                </aside>
                {sidebar === "open" && (
                  // Mesma alça do painel da direita (`startSideDrag`): sem
                  // linha em repouso, linha no hover. As margens negativas
                  // somam os 7px dela, então a barra continua encostada no
                  // terminal como antes — a alça só fica por cima da borda.
                  <div
                    onPointerDown={startSidebarDrag}
                    onDoubleClick={resetSidebarWidth}
                    className="relative z-10 -ml-[3px] -mr-[4px] flex w-[7px] shrink-0 cursor-col-resize items-stretch justify-center"
                  >
                    <span className="w-px bg-transparent transition-colors hover:bg-tyba-green/70" />
                  </div>
                )}
              </>
              )}

              <main
                ref={mainAreaRef}
                className={`relative flex min-h-0 min-w-0 flex-1 overflow-hidden${
                  agentsBelow ? " flex-col" : ""
                }`}
              >
                {gitScreenSession && activeWorkspace && (
                  <GitScreen
                    // Key com o tipo: Git, Docker e Serviços são irmãos aqui e
                    // podem ser da MESMA sessão (um saindo enquanto o outro entra).
                    // Só o id dava duas crianças com a mesma key, e o React
                    // deixava a tela órfã no DOM, sem fechar (trava de 2026-11-02).
                    key={`git:${gitScreenSession.id}`}
                    session={gitScreenSession}
                    // O repo da PRÓPRIA sessão da tela (worktree, senão o cwd
                    // dela), não o do painel em foco: branch, ↑↓, Pull, push e
                    // o "esta branch" do CI têm de bater com ela.
                    repoRoot={gitScreenSession.worktree?.path ?? cwdKeyOf(gitScreenSession.id)}
                    snapshots={repoSnapshots}
                    exiting={gitMotion.exiting}
                    editor={editorPref}
                    suggestAgent={reviewAgent.trim() === "codex" ? "codex" : "claude"}
                    onClose={() => void closeSideView(activeWorkspace.id).catch(() => {})}
                    onFocusSession={goToSession}
                    findSession={(id) => sessionById.get(id)}
                    onSendToAgent={sendReviewToAgent}
                    onResolveConflicts={resolveConflictsWithAgent}
                    onOpenSession={adoptOpenedSession}
                  />
                )}
                {dockerScreenSession && activeWorkspace && (
                  <DockerScreen
                    key={`docker:${dockerScreenSession.id}`}
                    session={dockerScreenSession}
                    workspaceId={activeWorkspace.id}
                    state={activeWorkspace.screens.docker}
                    host={dockerPanelHost}
                    repoRoot={
                      dockerScreenSession.id === activeId
                        ? (activeGitStatus?.root ?? null)
                        : null
                    }
                    exiting={dockerMotion.exiting}
                    // Sessão que a lista ainda não tem acabou de nascer, não morreu.
                    exitedOf={(id) => {
                      const s = sessionById.get(id);
                      return s ? isFinishedStatus(s.status) : false;
                    }}
                    onSessionsChanged={() => void refreshSessions()}
                    onClose={() => void closeSideView(activeWorkspace.id).catch(() => {})}
                  />
                )}
                {servicesScreenSession && activeWorkspace && (
                  <ServicesScreen
                    key={`services:${servicesScreenSession.id}`}
                    session={servicesScreenSession}
                    workspaceId={activeWorkspace.id}
                    state={activeWorkspace.screens.services}
                    hostAlias={servicesHostAlias}
                    exiting={servicesMotion.exiting}
                    labelOf={(id) => {
                      const loc = findSessionLocation(layout.workspaces, id);
                      const ws = loc && layout.workspaces.find((w) => w.id === loc.workspaceId);
                      return ws?.name ?? sessionById.get(id)?.title ?? null;
                    }}
                    onFocusSession={focusSessionOrNode}
                    onClose={() => void closeSideView(activeWorkspace.id).catch(() => {})}
                  />
                )}
                {(filesScreenSession || screenEditors.length > 0) && (
                  <FilesScreen
                    open={filesTarget !== null}
                    exiting={filesMotion.exiting}
                    workspace={activeWorkspace ?? null}
                    session={filesScreenSession}
                    editors={screenEditors}
                    findSession={(id) => sessionById.get(id)}
                    snapshot={
                      filesScreenSession
                        ? snapshotForDir(
                            repoSnapshots,
                            filesScreenSession.worktree?.path ?? cwdKeyOf(filesScreenSession.id),
                          )
                        : undefined
                    }
                    editorPref={editorPref}
                    finderShortcut={formatCombo(bindings.filesFinder)}
                    rootLabelOf={(owner, wsId) => {
                      const ws = layout.workspaces.find((w) => w.id === wsId);
                      const root = ws?.repo_root ?? owner.worktree?.path ?? null;
                      return root ? baseName(root.replace(/[/\\]+$/, "")) : (ws?.name ?? "");
                    }}
                    onClose={() =>
                      activeWorkspace && void closeSideView(activeWorkspace.id).catch(() => {})
                    }
                    onOpenDiff={(sid) => void openDiffContentTab(sid).catch(() => {})}
                    // O terminal novo nasce debaixo da tela: fecha ela para ele aparecer.
                    onRunInTerminal={(command) => {
                      if (activeWorkspace) void closeSideView(activeWorkspace.id).catch(() => {});
                      void runInTerminal(command);
                    }}
                  />
                )}
                <div
                  // Sem `px-2`, de propósito. O respiro morava AQUI, e o que
                  // ele abria era uma faixa de 8px do fundo do app entre a
                  // sidebar e o terminal — medido no `github-dark`: `#161b22`
                  // até x=223, `#0d1117` de 224 a 231, `#010409` daí em diante.
                  // Três superfícies em oito pixels, sem uma linha sequer. Um
                  // vazamento, não uma margem.
                  // O respiro dos cartões continua existindo: ele é do
                  // `BlockList`, que tem o seu próprio `px-2` por dentro.
                  // Painel de agentes embaixo (split): a coluna some como caixa
                  // (`contents`) e os filhos dela viram filhos do `<main>`, para
                  // o painel entrar entre os panes e a barra de status.
                  className={`min-h-0 min-w-0 flex-col ${
                    agentsBelow
                      ? "contents"
                      : sideVisible
                      ? sideExpanded
                        ? "hidden"
                        : agentsSideNarrow
                          ? "flex flex-1"
                          : "flex shrink-0"
                      : "flex flex-1"
                  }`}
                  style={
                    sideVisible && !sideExpanded && !agentsSideNarrow
                      ? // O `minWidth` não é redundante com o clamp do arrasto:
                        // a razão é persistida, então uma janela redimensionada
                        // para menos — ou um valor gravado antes deste conserto
                        // — reproduziria o transbordo sem ninguém arrastar nada.
                        {
                          width: `${(1 - sideRatio) * 100}%`,
                          minWidth: MAIN_MIN_PX,
                        }
                      : undefined
                  }
                >
                {containerStrip && (
                  <ContainerStrip
                    key={containerStrip.id}
                    containerId={containerStrip.id}
                    current={containerStrip.current}
                    onRestarted={() =>
                      setLogsRestart((prev) => ({
                        ...prev,
                        [containerStrip.id]: (prev[containerStrip.id] ?? 0) + 1,
                      }))
                    }
                  />
                )}
                {broadcastTargets.length > 1 && (
                  <BroadcastBar
                    targets={broadcastTargets}
                    enabled={broadcastOn}
                    selected={broadcastSet}
                    onToggle={toggleBroadcast}
                    onSelectedChange={setBroadcastSet}
                  />
                )}
                <div
                  ref={paneAreaRef}
                  // A folha do terminal (opção G): acrílico, colada na barra e
                  // na lateral — o material está em `[data-terminal-piece]`.
                  data-terminal-piece
                  className="relative min-h-0 flex-1 overflow-hidden"
                >
                  {searchOpen && activeId && (
                    <TerminalSearch
                      sessionId={activeId}
                      onClose={() => setSearchOpen(false)}
                    />
                  )}
                  {activeContent?.kind === "container-logs" && (
                    <ContainerLogsView
                      key={activeContent.containerId}
                      containerId={activeContent.containerId}
                      restartNonce={logsRestart[activeContent.containerId] ?? 0}
                    />
                  )}
                  {activeContent?.kind === "session-diff" &&
                    (sessionById.get(activeContent.session) ? (
                      <div className="absolute inset-0 flex">
                        <DiffView
                          key={activeContent.session}
                          session={sessionById.get(activeContent.session) as Session}
                          editor={editorPref}
                          suggestAgent={
                            reviewAgent.trim() === "codex" ? "codex" : "claude"
                          }
                          expanded
                          asTab
                          onToggleExpand={() => {}}
                          onClose={() =>
                            activeTab && void closeTabAndRefresh(activeTab.id)
                          }
                          onSendToAgent={(prompt) =>
                            sendReviewToAgent(
                              sessionById.get(activeContent.session) as Session,
                              prompt,
                            )
                          }
                          onResolveConflicts={(state) =>
                            resolveConflictsWithAgent(
                              sessionById.get(activeContent.session) as Session,
                              state,
                            )
                          }
                        />
                      </div>
                    ) : (
                      <div className="absolute inset-0 flex items-center justify-center text-[12px] text-tyba-text-faint">
                        {t("diffSessionGone")}
                      </div>
                    ))}
                  {activeContent?.kind === "pr-list" &&
                    (sessionById.get(activeContent.session) ? (
                      <PrListView
                        key={activeContent.session}
                        session={sessionById.get(activeContent.session) as Session}
                        onFocusSession={goToSession}
                        onOpenPr={(n) =>
                          void openGitScreen(activeContent.session, "prs", n).catch(() => {})
                        }
                      />
                    ) : (
                      <div className="absolute inset-0 flex items-center justify-center text-[12px] text-tyba-text-faint">
                        {t("diffSessionGone")}
                      </div>
                    ))}
                  {activeContent?.kind === "pr" &&
                    (sessionById.get(activeContent.session) ? (
                      <PrDetailView
                        key={`${activeContent.session}:${activeContent.number}`}
                        session={sessionById.get(activeContent.session) as Session}
                        number={activeContent.number}
                        onForward={async (sid, prompt) => {
                          const target = sessionById.get(sid);
                          if (target) await sendReviewToAgent(target, prompt);
                        }}
                        onOpenSession={adoptOpenedSession}
                      />
                    ) : (
                      <div className="absolute inset-0 flex items-center justify-center text-[12px] text-tyba-text-faint">
                        {t("diffSessionGone")}
                      </div>
                    ))}
                  {activeContent?.kind === "git-log" &&
                    (sessionById.get(activeContent.session) ? (
                      <GitHistoryView
                        key={activeContent.session}
                        session={sessionById.get(activeContent.session) as Session}
                      />
                    ) : (
                      <div className="absolute inset-0 flex items-center justify-center text-[12px] text-tyba-text-faint">
                        {t("diffSessionGone")}
                      </div>
                    ))}
                  {activeTab?.view === "connections" && (
                    <div className="absolute inset-0 flex">
                      <ConnectionsView
                        onConnect={(host) => void connectToHost(host)}
                        connectingHostIds={connectingHosts}
                        onConnectGroup={(group, hosts) =>
                          void connectGroup(group, hosts)
                        }
                        liveSessions={liveHostSessions}
                        onOpenSession={focusSessionOrNode}
                        liveDevices={liveDeviceSessions}
                        hereIds={hereSessionIds}
                        onOpenRemote={(hostId, id) => void openRemoteSession(hostId, id)}
                      />
                    </div>
                  )}
                  {activeTab?.view === "stats" && (
                    <div className="absolute inset-0 flex">
                      <StatsView />
                    </div>
                  )}
                  {activeTab?.view === "agent-board" && (
                    <div className="absolute inset-0 flex">
                      <AgentsBoard
                        sessions={sessions}
                        layout={layout}
                        activeSessionId={activeId}
                        nextAttentionCombo={bindings.nextAttentionSession}
                        onJump={jumpToAgent}
                        onNextAttention={goToNextAttention}
                      />
                    </div>
                  )}
                  {activeTab?.view === "workspace" && (
                    <div className="absolute inset-0 flex">
                      <WorktreesView
                        repoRoots={worktreeRepoRoots}
                        newWorktreeSessionCombo={bindings.newWorktreeSession}
                        onOpenSession={(path, name) =>
                          void newSession(path, name)
                        }
                        onFocusSession={goToSession}
                        onReviewSession={(id) =>
                          void openDiffContentTab(id).catch(() => {})
                        }
                      />
                    </div>
                  )}
                  {/* A launch config abre no lugar do shell, por cima de tudo
                      que estiver na área — inclusive das Configurações, de
                      onde ela costuma ser chamada. */}
                  {shownLaunchDraft && (
                    <div
                      className="tyba-git-screen absolute inset-0 z-30 flex"
                      data-exiting={launchMotion.exiting}
                      data-launch-editor
                    >
                      <LaunchConfigScreen
                        key={shownLaunchDraft.id ?? "nova"}
                        draft={shownLaunchDraft}
                        actionRef={launchActionRef}
                        onClose={() => setLaunchDraft(null)}
                        onSaved={refreshLaunchConfigs}
                        onOpen={(id) => void applyLaunchConfigById(id)}
                      />
                    </div>
                  )}
                  {activeTab?.view === "settings" && (
                    <div className="tyba-git-screen absolute inset-0 flex" data-exiting={settingsExiting}>
                      <SettingsView
                        initialSection={settingsSection}
                        onClose={closeSettingsAnimated}
                        onOpenConfig={() => void openUserConfig()}
                        launchConfigs={launchConfigs}
                        onApplyLaunchConfig={applyLaunchConfigById}
                        onEditLaunchConfig={editLaunchConfig}
                        onDeleteLaunchConfig={removeLaunchConfig}
                        onNewLaunchConfig={newLaunchConfig}
                        onRefreshLaunchConfigs={refreshLaunchConfigs}
                        version={version}
                        update={update}
                        detailsPref={detailsPref}
                        onDetailsPrefChange={changeDetailsPref}
                        bindings={bindings}
                        onBindingsChange={changeBindings}
                        accountName={accountName}
                        onAccountNameChange={changeAccountName}
                        showContainers={showContainers}
                        onShowContainersChange={changeShowContainers}
                        showGitStatus={showGitStatus}
                        onShowGitStatusChange={changeShowGitStatus}
                        shellIntegration={shellIntegration}
                        onShellIntegrationChange={changeShellIntegration}
                        startup={startup}
                        onStartupChange={changeStartup}
                        toolbarPref={toolbarPref}
                        onToolbarPrefChange={changeToolbarPref}
                        worktreeDefault={worktreeDefault}
                        onWorktreeDefaultChange={changeWorktreeDefault}
                        focusHud={focusHud}
                        onFocusHudChange={changeFocusHud}
                        richInputPref={richInputPref}
                        onRichInputPrefChange={(next) => {
                          void changeRichInputPref(next);
                        }}
                        richInputRegexInvalid={richInputRegexInvalid}
                        editor={editorPref}
                        onEditorChange={changeEditor}
                        reviewAgent={reviewAgent}
                        onReviewAgentChange={changeReviewAgent}
                        remote={{
                          hereIds: hereSessionIds,
                          onOpen: (hostId, id) => void openRemoteSession(hostId, id),
                        }}
                        profileActions={profileActions}
                      />
                    </div>
                  )}
                  {sessions.map((s) => {
                    // Sem painel em aba nenhuma, sem terminal. Ver
                    // `pannedSessions`: a lista de sessões guarda as mortas, e
                    // construir um xterm para cada uma era o grosso do custo
                    // de abertura.
                    if (!pannedSessions.has(s.id)) return null;
                    const paneRect =
                      paneLayout?.panes.find((p) => p.session === s.id) ??
                      null;
                    return renderPane(s, paneRect);
                  })}
                  {/* Pane de um processo que esta janela não tem (outra
                      instância o abriu no mesmo daemon): só o marcador, sem
                      terminal e sem teclado. */}
                  {paneLayout?.panes
                    .filter((p) => !sessionById.has(p.session))
                    .map((p) => (
                      <div
                        key={p.pane}
                        className="tyba-pane-elsewhere pointer-events-none absolute flex items-center justify-center text-[12px] text-[var(--tyba-text-muted)]"
                        style={{
                          left: `${p.x}%`,
                          top: `${p.y}%`,
                          width: `${p.w}%`,
                          height: `${p.h}%`,
                        }}
                      >
                        {t("paneElsewhere")}
                      </div>
                    ))}
                  {/* Onde o foco está: foco B (dono, 2026-11-18) — sem marca
                      no painel ativo; quem diz "é aqui" é o contraste dos
                      outros, apagados (`.tyba-pane[data-pane-dim]`). */}
                  {paneDrag &&
                    (() => {
                      // Quadros Z3/Z4: o alvo acende (centro troca, borda
                      // move) e o fantasma segue o mouse.
                      const drop = paneDrag.drop;
                      const target = drop
                        ? paneLayout?.panes.find((p) => p.pane === drop.pane)
                        : undefined;
                      const targetSession = target
                        ? sessionById.get(target.session)
                        : undefined;
                      return (
                        <>
                          {drop && target && (
                            <div
                              className="pointer-events-none absolute z-30"
                              style={{
                                left: `${target.x}%`,
                                top: `${target.y}%`,
                                width: `${target.w}%`,
                                height: `${target.h}%`,
                              }}
                            >
                              {drop.kind === "swap" ? (
                                <div className="absolute inset-[22%] flex items-center justify-center rounded-[6px] bg-[color-mix(in_srgb,var(--tyba-primary)_14%,transparent)] text-[11.5px] font-medium text-[var(--tyba-primary)] [box-shadow:inset_0_0_0_1.5px_var(--tyba-primary)]">
                                  {t("paneDropSwap")}
                                </div>
                              ) : (
                                <div
                                  className="absolute flex items-center justify-center rounded-[6px] bg-[color-mix(in_srgb,var(--tyba-cyan)_14%,transparent)] text-[11.5px] font-medium text-[var(--tyba-cyan)] [box-shadow:inset_0_0_0_1.5px_var(--tyba-cyan)]"
                                  style={DROP_EDGE_STYLE[drop.side]}
                                >
                                  {t(`paneDropMove_${drop.side}`, {
                                    title: targetSession ? paneHeadName(targetSession) : "",
                                  })}
                                </div>
                              )}
                            </div>
                          )}
                          <div
                            className="pointer-events-none absolute z-40 flex w-[150px] items-center gap-1.5 rounded-[8px] bg-[var(--tyba-glass-float)] px-[9px] py-1.5 text-[11px] text-tyba-text [box-shadow:var(--tyba-lens),var(--tyba-shadow-md)]"
                            style={{ left: paneDrag.x + 12, top: paneDrag.y + 12 }}
                          >
                            <TerminalGlyph size={11} className="shrink-0" />
                            <span className="truncate">{paneDrag.label}</span>
                          </div>
                        </>
                      );
                    })()}
                  {paneLayout?.dividers.map((d) => (
                    <div
                      key={d.split}
                      onPointerDown={startDividerDrag(d)}
                      className={`tyba-pane-divider absolute z-10 flex items-center justify-center ${
                        d.kind === "v"
                          ? "w-[7px] -translate-x-1/2 cursor-col-resize"
                          : "h-[7px] -translate-y-1/2 cursor-row-resize"
                      }`}
                      style={
                        d.kind === "v"
                          ? {
                              left: `${d.at}%`,
                              top: `${d.crossStart}%`,
                              height: `${d.crossLength}%`,
                            }
                          : {
                              top: `${d.at}%`,
                              left: `${d.crossStart}%`,
                              width: `${d.crossLength}%`,
                            }
                      }
                    >
                      <span
                        // Mesmo peso do divisor do painel lateral: são a mesma
                        // peça de linguagem visual e destoar entre elas se lê
                        // como defeito.
                        // No claro, o fio do quadro ShellSplit (`.pane+.pane`):
                        // glass-line e sem hover (`.tyba-mk-divider`).
                        className={`tyba-mk-divider rounded-full bg-tyba-border-strong/60 transition-colors hover:bg-tyba-green/70 ${
                          d.kind === "v" ? "h-full w-px" : "h-px w-full"
                        }`}
                      />
                    </div>
                  ))}
                  {!activeTab && (
                    // Quadro DirAB: centrada na área à direita da barra lateral.
                    <div className="absolute inset-0 flex flex-col items-center justify-center">
                      <EmptySessions
                        hasWorkspaces={ownWorkspaces.length > 0}
                        bindings={bindings}
                        hosts={sshHosts}
                        onLaunch={launchFromEmpty}
                        onChooseFolder={async () => {
                          const dir = await openFileDialog({
                            directory: true,
                            multiple: false,
                          });
                          return typeof dir === "string" ? dir : null;
                        }}
                        onNewTab={() => void newTab()}
                        onConnectSsh={() =>
                          sshHosts.length > 0
                            ? setHostPickerOpen(true)
                            : void openViewTab("connections").catch(() => {})
                        }
                        onOrbit={() => {
                          (document.activeElement as HTMLElement | null)?.blur();
                          setOrbitOpen(true);
                        }}
                        onPalette={() => openPalette("actions")}
                      />
                    </div>
                  )}
                  {activeSession && richInputVisible && !ownsCommandLine && (() => {
                    // Flutua sobre o rodapé do painel ativo em vez de ocupar
                    // uma faixa abaixo dele: abrir e fechar a caixa não
                    // redimensiona o PTY, e o agente segue com o painel todo.
                    const rect = paneLayout?.panes.find(
                      (p) => p.session === activeSession.id,
                    );
                    return (
                      <div
                        // Flutua acima do editor de launch config: sai da vista
                        // sem desmontar, para o rascunho dela ficar.
                        className={`absolute z-40 px-4 pb-4${launchEditing ? " hidden" : ""}`}
                        style={
                          rect
                            ? {
                                left: `${rect.x}%`,
                                width: `${rect.w}%`,
                                bottom: `${100 - rect.y - rect.h}%`,
                              }
                            : { left: 0, right: 0, bottom: 0 }
                        }
                      >
                        <RichInput
                          key={activeSession.id}
                          sessionId={activeSession.id}
                          pref={richInputPref}
                          focusNonce={richInputFocusNonce}
                          openedExplicitly={richInputOpened.has(activeSession.id)}
                          prefill={launchPrefills[activeSession.id] ?? null}
                          onFocusChange={(focused) => {
                            richInputFocused.current = focused;
                          }}
                          onClose={() => closeRichInput(activeSession.id)}
                        />
                      </div>
                    );
                  })()}
                </div>
                {/* Rodapé da COLUNA do terminal (quadro Shell): começa à direita da
                    lateral e para onde o terminal para. Some junto com a coluna
                    quando o painel lateral vai para tela cheia (`hidden`), então não
                    empilha com o rodapé do painel nem monta o `RichInput` num
                    `display: none`. */}
                {activeTab && activeWorkspace && (
                  <Toolbar
                    hints={[
                      {
                        key: "actions",
                        label: t("hintCommands"),
                        combo: bindings.paletteActions,
                        onClick: () => openPalette("actions"),
                      },
                      {
                        key: "history",
                        label: t("hintHistory"),
                        combo: bindings.paletteHistory,
                        onClick: () => openPalette("history"),
                      },
                      {
                        key: "snippets",
                        label: t("hintSnippets"),
                        combo: bindings.paletteSnippets,
                        onClick: () => openPalette("snippets"),
                      },
                      {
                        key: "shortcuts",
                        label: t("hintShortcuts"),
                        icon: <Kbd>?</Kbd>,
                        onClick: () => setShortcutsOpen((open) => !open),
                      },
                    ]}
                    pref={toolbarPref}
                    cwd={activeChips.cwd}
                    branch={activeChips.branch}
                    snapshot={activeChips.snapshot}
                    remoteChanged={activeChips.remoteChanged}
                    hasWorktree={Boolean(
                      activeSession?.worktree ??
                        worktreeSessionOf(activeWorkspace)?.worktree,
                    )}
                    onOpenDiff={() => {
                      if (launchBlocks("openScreen")) return;
                      const target = activeSession?.worktree
                        ? activeSession
                        : (worktreeSessionOf(activeWorkspace) ?? activeSession);
                      if (target) void openDiffContentTab(target.id).catch(() => {});
                    }}
                    showRichInput={richInputEligible && !richInputVisible && !launchEditing}
                    richInputCombo={bindings.richInput}
                    onOpenRichInput={() => {
                      if (activeId) openRichInput(activeId);
                    }}
                    suggestPlugin={
                      (activeId && detectedBySession.get(activeId)?.suggestPlugin) ||
                      false
                    }
                    sessionId={activeId ?? null}
                    pill={footerPill}
                    rootRef={footerRef}
                    last={agentsBelow}
                  />
                )}
                </div>
                {sideVisible && activeWorkspace && (
                  <>
                    {!sideExpanded && !agentsSideNarrow && (
                      <div
                        onPointerDown={startSideDrag}
                        className="z-10 flex w-[7px] shrink-0 cursor-col-resize items-stretch justify-center"
                      >
                        {/* Sem linha em repouso, de propósito: quem separa as
                            duas regiões é o degrau de fundo (o painel é
                            `surface`, o terminal é `sunken`), não um traço.
                            Enquanto a linha existia ela era a ÚNICA separação
                            da metade de baixo pra baixo — medido, os dois lados
                            davam rgb(22,19,19) idênticos ali —, e por isso
                            precisava do peso de régua para se sustentar.
                            A linha volta no hover, que é quando ela vira
                            affordance de arrastar em vez de moldura. */}
                        <span className="w-px bg-transparent transition-colors hover:bg-tyba-green/70" />
                      </div>
                    )}
                    {agentsBelow ? (
                      <div
                        onPointerDown={startAgentsBelowDrag}
                        className="z-10 -mb-[7px] flex h-[7px] shrink-0 cursor-row-resize flex-col justify-start"
                      >
                        <span className="h-px bg-[var(--tyba-line)] transition-colors hover:bg-tyba-green/70" />
                      </div>
                    ) : (
                      agentsSideNarrow &&
                      renderSideView?.startsWith("agents:") && (
                        <div
                          onPointerDown={startAgentsSideDrag}
                          className="z-10 -mr-[7px] flex w-[7px] shrink-0 cursor-col-resize items-stretch justify-center"
                        >
                          <span className="w-px bg-transparent transition-colors hover:bg-tyba-green/70" />
                        </div>
                      )
                    )}
                    <div
                      // `bg-tyba-surface` explícito é o que faz a separação
                      // existir: sem ele o degrau para o terminal só aparecia
                      // na metade de cima e sumia na de baixo, onde os dois
                      // lados mediam a mesma cor. Fundo constante é o que
                      // permite a linha do divisor recuar para o hover.
                      // Mockups Painel*: no escuro `#0a0a0b`, no claro o vidro
                      // a 62%, sempre com a linha fina à esquerda.
                      style={
                        sideExpanded
                          ? undefined
                          : agentsBelow
                            ? {
                                height: agentsHeight,
                                maxHeight: `calc(100% - ${MAIN_MIN_HEIGHT_PX}px)`,
                              }
                          : agentsSideNarrow
                            ? {
                                width: narrowPanelWidth(renderSideView, agentsWidth),
                                maxWidth: `calc(100% - ${MAIN_MIN_PX}px)`,
                              }
                            : { minWidth: SIDE_MIN_PX }
                      }
                      className={`flex min-h-0 min-w-0 ${
                        agentsSideNarrow
                          ? "tyba-side-sheet shrink-0"
                          : "tyba-side-sheet flex-1"
                      }${
                        renderSideView?.startsWith("agents:")
                          ? agentsMotion.exiting
                            ? " tyba-panel-exit"
                            : agentsBelow
                              ? " motion-safe:animate-tyba-panel-up"
                              : " motion-safe:animate-tyba-panel-in"
                          : ""
                      }`}
                      role="complementary"
                      aria-label={t("sidePanelNav")}
                      onKeyDown={(e) => {
                        const target = e.target as HTMLElement;
                        // Evento de portal (popover, select) borbulha pela
                        // árvore React mas não está no DOM do painel: o Esc
                        // é dele, não do painel.
                        if (!e.currentTarget.contains(target)) return;
                        if (
                          escClosesPanel({
                            key: e.key,
                            defaultPrevented: e.defaultPrevented,
                            targetEditable:
                              target.isContentEditable ||
                              target.tagName === "INPUT" ||
                              target.tagName === "TEXTAREA" ||
                              target.tagName === "SELECT",
                          })
                        ) {
                          void closeSideView(activeWorkspace.id).catch(
                            () => {},
                          );
                        }
                      }}
                    >
                      {renderSideView?.startsWith("history:") ? (
                        historyPanelTarget ? (
                          <HistoryPanel
                            key={historyPanelTarget.id}
                            session={historyPanelTarget}
                            repoRoot={
                              historyPanelTarget.id === activeId
                                ? (activeGitStatus?.root ?? null)
                                : null
                            }
                            onInsert={(command) =>
                              injectInto(historyPanelTarget.id, command)
                            }
                            onClose={() =>
                              void closeSideView(activeWorkspace.id).catch(
                                () => {},
                              )
                            }
                          />
                        ) : (
                          <div className="flex flex-1 items-center justify-center text-[12px] text-tyba-text-faint">
                            {t("diffSessionGone")}
                          </div>
                        )
                      ) : renderSideView === "agent-queue" ? (
                        <AgentsQueue
                          sessions={sessions}
                          layout={layout}
                          approvals={approvals}
                          detected={detectedAgents}
                            onJump={jumpToAgent}
                          onReviewDiff={(id) =>
                            void openDiffContentTab(id).catch(() => {})
                          }
                          onClose={() =>
                            void closeSideView(activeWorkspace.id).catch(
                              () => {},
                            )
                          }
                        />
                      ) : renderSideView?.startsWith("agents:") ? (
                        agentsTarget ? (
                          <SubagentDetail
                            key={agentsTarget.id}
                            sessionId={agentsTarget.id}
                            snapshot={
                              subagentsBySession.get(agentsTarget.id) ?? null
                            }
                            expanded={sideExpanded}
                            below={agentsBelow}
                            approvals={approvals}
                            onToggleExpand={() =>
                              void setSideViewExpanded(
                                activeWorkspace.id,
                                !sideExpanded,
                              ).catch(() => {})
                            }
                            onClose={() =>
                              void closeSideView(activeWorkspace.id).catch(
                                () => {},
                              )
                            }
                            onStep={(agentId) =>
                              void focusSubagent(agentsTarget.id, agentId).catch(
                                () => {},
                              )
                            }
                          />
                        ) : (
                          <div className="flex flex-1 items-center justify-center text-[12px] text-tyba-text-faint">
                            {t("agentsSessionGone")}
                          </div>
                        )
                      ) : containerFilesTarget(renderSideView) ? (
                        <ContainerFilesPanel
                          key={containerFilesTarget(renderSideView) as string}
                          containerId={containerFilesTarget(renderSideView) as string}
                          onClose={() =>
                            void closeSideView(activeWorkspace.id).catch(() => {})
                          }
                        />
                      ) : sideTarget ? (
                        <DiffView
                          key={sideTarget.id}
                          session={sideTarget}
                          editor={editorPref}
                          suggestAgent={
                            reviewAgent.trim() === "codex" ? "codex" : "claude"
                          }
                          expanded={sideExpanded}
                          onToggleExpand={() =>
                            void setSideViewExpanded(
                              activeWorkspace.id,
                              !sideExpanded,
                            ).catch(() => {})
                          }
                          onClose={() =>
                            void closeSideView(activeWorkspace.id).catch(
                              () => {},
                            )
                          }
                          onSendToAgent={(prompt) =>
                            sendReviewToAgent(sideTarget, prompt)
                          }
                          onResolveConflicts={(state) =>
                            resolveConflictsWithAgent(sideTarget, state)
                          }
                        />
                      ) : (
                        <div className="flex flex-1 items-center justify-center text-[12px] text-tyba-text-faint">
                          {t("diffSessionGone")}
                        </div>
                      )}
                    </div>
                  </>
                )}
              </main>

              {/* O Inbox abre pela direita, do lado do ícone dele no header
                  (dono, 2026-11-19). */}
              <ErrorBoundary region="notificações">
                <NotificationsInbox
                  sessions={sessions}
                  approvals={approvals}
                  open={inboxOpen}
                  onOpenChange={setInboxOpen}
                  onGoToSession={goToSession}
                  onGoToRemote={goToRemote}
                  hosts={inboxHosts}
                  onBadgeChange={setInboxBadge}
                  onResumedNode={(node) => {
                    // Vai ao nó retomado no Orbit (o terminal de baixo larga o foco).
                    (document.activeElement as HTMLElement | null)?.blur();
                    setOrbitOpen(true);
                    setOrbitFocus((f) => ({ node, nonce: (f?.nonce ?? 0) + 1 }));
                  }}
                />
              </ErrorBoundary>

              <ShortcutsPanel
                open={shortcutsOpen}
                bindings={bindings}
                onClose={() => setShortcutsOpen(false)}
              />
          </>
        </div>
        </div>
      </div>
    </TooltipProvider>
  );
}
