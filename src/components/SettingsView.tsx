import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { searchSettings } from "../lib/settingsSearch";
import { Trans, useTranslation } from "react-i18next";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import { changelogUrl } from "@/lib/changelog";
import {
  ArrowClockwise,
  Bell,
  CaretDoubleLeft,
  CaretDoubleRight,
  CircleHalf,
  Code,
  Copy,
  DownloadSimple,
  FolderOpen,
  Gear,
  Globe,
  Keyboard,
  Lock,
  MagnifyingGlass,
  PenNib,
  Play,
  Plug,
  Plus,
  ShieldCheck,
  TerminalWindow,
  Trash,
  User,
  Users,
  X,
} from "@phosphor-icons/react";

import { Input } from "@/components/ui/input";
import { cn } from "@/lib/utils";
import { Select } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import {
  SETTING_FIELD,
  SettingButton,
  SettingFixed,
  SettingGroup,
  SettingLine,
  SettingNote,
  SettingSegment,
  SettingStatus,
} from "./settings/rows";
import { fileLinksEnabled, setFileLinksEnabled } from "../lib/fileLinks";
import { ThemePicker } from "./settings/ThemePicker";
import { IS_MAC } from "@/lib/platform";
import {
  DEFAULT_SOUNDS,
  NOTIFY_KINDS,
  notifyEnabled,
  soundChoice,
  soundsFor,
  type SoundByKind,
  type SoundWhen,
} from "@/lib/notifyPrefs";
import { ClaudePluginSetting } from "./ClaudePluginSetting";
import { SshSection } from "./settings/SshSection";
import { TailnetSection } from "./settings/TailnetSection";
import { ProfilesSection, type ProfileActions } from "./settings/ProfilesSection";
import { PermissionsSection } from "./settings/PermissionsSection";
import { CliSection } from "./settings/CliSection";
import { AppIconPicker } from "./AppIconPicker";
import { LANGUAGES, setLanguage, type LanguageCode } from "../i18n";
import {
  getUiFont,
  onUiFontChange,
  setUiFont,
  UI_FONT_LABELS,
  UI_FONTS,
  type UiFont,
} from "../font";
import {
  getUiScale,
  onUiScaleChange,
  parseUiScale,
  setUiScale,
  UI_SCALES,
  type UiScale,
} from "../uiScale";
import {
  getEffectiveBase,
  getThemeMode,
  onEffectiveBaseChange,
  onThemeModeChange,
  setThemeMode,
  type Theme,
  type ThemeMode,
} from "../theme";
import {
  appBuildInfo,
  diagnosticModeGet,
  diagnosticModeSet,
  diagnosticRevealLogs,
  getPref,
  getThemeState,
  importThemeCmd,
  listEditors,
  listThemes,
  onThemeChanged,
  setPref,
  type BuildInfo,
  type EditorInfo,
  type ThemeState,
  type UpdateStatus,
  type LaunchConfig,
  type LaunchConfigId,
  userConfigPath,
  dockerAvailable,
  openNotificationSettings,
  testNotification,
  notificationPermission,
  listApprovedConfigs,
  type ApprovedRepoConfig,
  type NotifyPermission,
  previewNotifySound,
  updateCheck,
} from "../lib/ipc";
import { formatDiagnostics, platformLabel } from "../lib/diagnostics";
import { openExternalUrl, writeClipboardText } from "../lib/clipboard";
import {
  TERMINAL_FONTS,
  getTerminalFont,
  parseTerminalFont,
  setTerminalFont,
  type TerminalFont,
} from "../lib/terminalFont";
import { commitUrl, docsUrl, LICENSE_NAME, LICENSE_URL, REPO_URL, themeDocsUrl } from "../lib/links";
import {
  actionsByCategory,
  ACTION_LABEL_KEYS,
  captureState,
  comboOf,
  formatCombo,
  KEY_CATEGORY_LABEL_KEYS,
  type Bindings,
  type KeyAction,
  DEFAULT_BINDINGS,
} from "../lib/keys";
import { Shortcut } from "@/components/ui/kbd";
import { toastError } from "../lib/toast";
import {
  FONT_SIZE_EVENT,
  getDefaultFontSize,
  getDefaultLineHeight,
  setDefaultFontSize,
  setDefaultLineHeight,
} from "./TerminalView";
import { ShellSettings } from "./ShellSettings";
import { ToolbarChipsEditor } from "./ToolbarChipsEditor";
import type { SubagentsView } from "./PaneDock";
import {
  agentCommandsFromRegex,
  agentRegexFromCommands,
  type RichInputPref,
} from "../lib/richInput";
import { DEFAULT_TOOLBAR, type ToolbarPref } from "../lib/repoSnapshots";
import { parseStartupMode } from "../lib/startup";

/// Espelha `session::StartupMode` no core: o que fazer com as sessões que não
/// sobreviveram ao fechamento do app.
export type StartupMode = "resume" | "keep_layout" | "fresh";
export type DetailsPref = "on" | "off";

type Section =
  | "general"
  | "appearance"
  | "terminal"
  | "agents"
  | "profiles"
  | "permissions"
  | "notifications"
  | "integrations"
  | "cli"
  | "security"
  | "shortcuts"
  | "about";

/**
 * As seções, na ordem da lista do quadro "Configurações (aprovada)". Atalhos
 * não está no quadro; fica antes de Sobre para não sumir.
 */
const SECTIONS: { id: Section; label: string; sub: string; icon: React.ReactNode }[] = [
  { id: "general", label: "settingsGeneral", sub: "cfgSubGeneral", icon: <Gear size={16} /> },
  { id: "appearance", label: "settingsAppearance", sub: "cfgSubAppearance", icon: <CircleHalf size={16} /> },
  { id: "terminal", label: "settingsTerminal", sub: "cfgSubTerminal", icon: <Code size={16} /> },
  { id: "agents", label: "settingsAgents", sub: "cfgSubAgents", icon: <User size={16} /> },
  { id: "profiles", label: "settingsProfiles", sub: "cfgSubProfiles", icon: <Users size={16} /> },
  // Quadro PermissoesMac (M1): depois de Perfis, só no macOS.
  ...(IS_MAC
    ? [{ id: "permissions" as const, label: "settingsPermissions", sub: "cfgSubPermissions", icon: <Lock size={16} /> }]
    : []),
  { id: "notifications", label: "settingsNotifications", sub: "cfgSubNotifications", icon: <Bell size={16} /> },
  { id: "integrations", label: "settingsIntegrations", sub: "cfgSubIntegrations", icon: <Plug size={16} /> },
  // Quadro "Configurações › CLI · 2.2": seção própria logo depois de Integrações.
  { id: "cli", label: "settingsCli", sub: "cfgSubCli", icon: <TerminalWindow size={16} /> },
  { id: "security", label: "settingsSecurity", sub: "cfgSubSecurity", icon: <ShieldCheck size={16} /> },
  { id: "shortcuts", label: "settingsShortcuts", sub: "shortcutsHint", icon: <Keyboard size={16} /> },
  { id: "about", label: "settingsAbout", sub: "cfgSubAbout", icon: <Globe size={16} /> },
];

/** Dica do atalho de abertura (quadro: "Claude em ~/projetos/api, dois
 *  painéis."): o agente do primeiro painel de agente, a pasta e, com mais de
 *  um painel, quantos. */
function launchHint(config: LaunchConfig, t: ReturnType<typeof useTranslation>["t"]): string {
  const agentSlot = config.slots.find((s) => s.kind.type === "agent");
  const runner = agentSlot?.kind.type === "agent" ? agentSlot.kind.runner : null;
  const who =
    runner === null
      ? t("launchHintShell")
      : runner === "claude_code"
        ? "Claude"
        : runner === "codex"
          ? "Codex"
          : runner === "opencode"
            ? "OpenCode"
            : runner.custom;
  return t(config.slots.length > 1 ? "launchHintPanes" : "launchHintOne", {
    who,
    path: config.repo_root,
    count: config.slots.length,
  });
}

const GIT_JAIL_KEY = "security.git_jail";

/** As regras que o core impõe e que nenhuma configuração desliga. */
const SECURITY_RULES = ["cfgRuleMain", "cfgRuleSecrets", "cfgRuleKill"];

/**
 * Segurança: o que é fixo aparece como leitura (cadeado + "Fixo"), para
 * ninguém procurar um interruptor que não existe; o agente roda livre.
 */
function SecuritySection() {
  const { t, i18n } = useTranslation();
  // Quem aprovou qual `.tyba/config.toml` (o core guarda o consentimento).
  const [approved, setApproved] = useState<ApprovedRepoConfig[] | null>(null);
  const [showApproved, setShowApproved] = useState(false);
  // `[security] git_jail`: ausente é ligada; só `false` desliga.
  const [gitJail, setGitJail] = useState(true);
  useEffect(() => {
    void listApprovedConfigs()
      .then(setApproved)
      .catch(() => {});
    void getPref(GIT_JAIL_KEY)
      .then((v) => setGitJail(v !== "false"))
      .catch(() => {});
  }, []);
  return (
    <>
      <SettingGroup title={t("cfgGroupAlways")}>
        {SECURITY_RULES.map((key) => (
          <SettingLine key={key} label={t(key)} hint={t(`${key}Hint`)}>
            <SettingFixed>{t("cfgFixed")}</SettingFixed>
          </SettingLine>
        ))}
      </SettingGroup>
      <SettingGroup title={t("securityAgent")}>
        <SettingLine label={t("cfgRuleFree")} hint={t("cfgRuleFreeHint")} />
        <SettingLine
          label={t("cfgRepoConfig")}
          hint={
            <>
              <Trans
                i18nKey="cfgRepoConfigHint"
                components={{ file: <span className="font-mono text-[12.5px] text-tyba-text" /> }}
              />
              {approved && <> {t("cfgRepoApproved", { count: approved.length, n: spelled(approved.length, i18n.language) })}</>}
            </>
          }
          below={
            showApproved && approved ? (
              <ul className="flex flex-col gap-1 text-[12.5px]">
                {approved.length === 0 && <li className="text-tyba-text-faint">{t("cfgRepoApprovedNone")}</li>}
                {approved.map((c) => (
                  <li key={c.repo_root} className="flex items-baseline gap-3">
                    <span className="min-w-0 truncate font-mono text-tyba-text" title={c.repo_root}>
                      {homeShort(c.repo_root)}
                    </span>
                    <span className="ml-auto shrink-0 text-tyba-text-faint">
                      {c.current
                        ? t("cfgRepoApprovedAt", { date: new Date(c.decided_at).toLocaleDateString(i18n.language) })
                        : t("cfgRepoApprovedChanged")}
                    </span>
                  </li>
                ))}
              </ul>
            ) : undefined
          }
        >
          <SettingButton onClick={() => setShowApproved((v) => !v)} aria-expanded={showApproved}>
            {showApproved ? t("cfgRepoApprovedHide") : t("cfgRepoApprovedShow")}
          </SettingButton>
        </SettingLine>
        <SettingLine label={t("cfgGitJail")} hint={t(gitJail ? "cfgGitJailHint" : "cfgGitJailOffHint")}>
          <Switch
            checked={gitJail}
            aria-label={t("cfgGitJail")}
            onCheckedChange={(c) => {
              const prev = gitJail;
              setGitJail(c);
              void setPref(GIT_JAIL_KEY, c ? "true" : "false").catch(() => setGitJail(prev));
            }}
          />
        </SettingLine>
      </SettingGroup>
    </>
  );
}

/**
 * O que a busca conhece, por seção: chaves de i18n do nome. A descrição é a
 * chave `<nome>Hint` quando existe. Atalhos entram inteiros.
 */
// Função e não constante: as listas que ela usa moram mais abaixo no módulo.
const searchKeys = (): Record<Section, string[]> => ({
  general: ["cfgName", "language", "cfgStartup", "cfgSessionDir"],
  appearance: [
    "colorMode",
    "settingsThemes",
    "cfgFont",
    "cfgUiFont",
    "cfgSize",
    "cfgLineHeight",
    "cfgUiScale",
    "cfgCollapse",
    "cfgGitStatus",
    "sidebarDetails",
    "cfgFooter",
    "cfgFooterArrange",
    "appIconSection",
  ],
  terminal: [
    "promptModeTitle",
    "cfgAutoOpen",
    "autocompleteShowUses",
    "cfgZsh",
    "cfgHistoryOn",
    "cfgHistoryImport",
    "cfgHistoryClear",
    "settingsSnippets",
  ],
  agents: [
    ...COMPOSER_TOGGLES.map((r) => r.label),
    "cfgSendWith",
    "cfgAgentCommands",
    "richInputShowOnMatch",
    "worktreeDefaultPref",
    "cfgFocusHud",
    "cfgReviewer",
    "cfgGroupLaunch",
  ],
  profiles: ["cfgGroupProfiles", "profileNew", "profileDefault", "profileGitAccess"],
  permissions: [
    "permGroupRecommended",
    "permGroupWhenNeeded",
    "perm_full_disk_access",
    "perm_notifications",
    "perm_app_data",
    "perm_screen_capture",
    "perm_microphone",
    "perm_local_network",
    "perm_developer_tools",
  ],
  notifications: [...NOTIFY_KINDS.map((k) => NOTIFY_LABELS[k.id] ?? k.label), "cfgSoundWhen", "cfgSoundWhich", "cfgMacos"],
  integrations: ["cfgClaudeCode", "cfgDocker", "cfgGroupSsh", "sshTypedDetect", "sshTypedWhen", "cfgEditor", "cfgFileLinks"],
  cli: ["cliCommandName", "cliSkill", "cliTry", "cliDocs", "cliCmdSee", "cliCmdRead", "cliCmdRun", "cliCmdSend", "cliCmdLayout"],
  security: [...SECURITY_RULES, "cfgRuleFree", "cfgRepoConfig", "cfgGitJail"],
  shortcuts: Object.values(ACTION_LABEL_KEYS),
  about: ["version", "aboutDiagnostics", "aboutDocs", "aboutWhatChanged"],
});

/** Quadro: "Dois aprovados." — o número por extenso até dez. */
const SPELLED: Record<string, string[]> = {
  pt: ["nenhum", "um", "dois", "três", "quatro", "cinco", "seis", "sete", "oito", "nove", "dez"],
  en: ["none", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"],
};
function spelled(n: number, language: string): string {
  const word = (SPELLED[language.split("-")[0]] ?? SPELLED.en)[n] ?? String(n);
  return word.charAt(0).toUpperCase() + word.slice(1);
}

/** `/Users/x/.tyba/config.toml` → `~/.tyba/config.toml`. */
function homeShort(path: string): string {
  return path.replace(/^\/(?:Users|home)\/[^/]+/, "~");
}

/**
 * A lista de seções, à direita: ícone e nome; o escolhido ganha a mancha azul
 * atrás do ícone e o nome em negrito, sem pílula. Fechar fica embaixo, com o
 * Esc. Recolhida fica só o ícone, com o nome no tooltip.
 */
function SettingsRail({
  section,
  onSection,
  collapsed,
  onToggle,
  onClose,
  search,
}: {
  section: Section;
  onSection: (section: Section) => void;
  collapsed: boolean;
  onToggle: () => void;
  onClose: () => void;
  search: React.ReactNode;
}) {
  const { t } = useTranslation();
  const item = (
    key: string,
    icon: React.ReactNode,
    label: string,
    onClick: () => void,
    active = false,
    trailing?: React.ReactNode,
  ) => (
    <Tooltip key={key}>
      <TooltipTrigger asChild>
        <button
          type="button"
          onClick={onClick}
          aria-label={label}
          aria-current={active ? "page" : undefined}
          className={`flex h-9 shrink-0 items-center gap-2.5 rounded-[10px] text-left text-[13px] transition-colors focus-visible:outline-none focus-visible:[box-shadow:var(--tyba-focus-ring)] ${
            collapsed ? "w-10 justify-center" : "px-2"
          } ${active ? "font-bold text-tyba-text" : "text-tyba-text-muted hover:text-tyba-text"}`}
        >
          <span
            className={`grid size-[26px] shrink-0 place-items-center rounded-[8px] ${
              active
                ? "bg-tyba-blue-tint text-tyba-blue shadow-[0_0_14px_2px_color-mix(in_srgb,var(--tyba-blue)_18%,transparent)]"
                : ""
            }`}
          >
            {icon}
          </span>
          {!collapsed && <span className="min-w-0 flex-1 truncate">{label}</span>}
          {!collapsed && trailing}
        </button>
      </TooltipTrigger>
      {collapsed && <TooltipContent side="left">{label}</TooltipContent>}
    </Tooltip>
  );
  return (
    <nav
      aria-label={t("cfgSections")}
      className={`flex shrink-0 flex-col gap-0.5 border-l border-[var(--tyba-line)] px-2.5 py-3 ${
        collapsed ? "w-[60px] items-center" : "w-[208px]"
      }`}
    >
      {!collapsed && <div className="pb-2">{search}</div>}
      {SECTIONS.map((s) => item(s.id, s.icon, t(s.label), () => onSection(s.id), s.id === section))}
      <span className="flex-1" />
      {item(
        "toggle",
        collapsed ? <CaretDoubleLeft size={14} /> : <CaretDoubleRight size={14} />,
        collapsed ? t("settingsRailExpand") : t("settingsRailCollapse"),
        onToggle,
      )}
      <div className="mx-1.5 my-2 h-px self-stretch bg-[var(--tyba-line)]" />
      {item(
        "close",
        <X size={16} />,
        t("close"),
        onClose,
        false,
        <kbd className="ml-auto font-[inherit] text-[11.5px] text-tyba-text-faint">Esc</kbd>,
      )}
    </nav>
  );
}

interface Props {
  /** Fecha a tela e volta para onde estava. */
  onClose: () => void;
  /**
   * Abre (ou leva) a tela direto nesta seção — o "Ajustar" do toast da troca
   * SSH pede `ssh`, que hoje mora em Integrações › Hosts SSH.
   */
  initialSection?: Section | "ssh";
  /** Abre o `config.toml` no editor do TYBA. */
  onOpenConfig: () => void;
  launchConfigs: LaunchConfig[];
  onApplyLaunchConfig: (id: LaunchConfigId) => void;
  onEditLaunchConfig: (id: LaunchConfigId) => void;
  onDeleteLaunchConfig: (id: LaunchConfigId) => void;
  onNewLaunchConfig: () => void;
  onRefreshLaunchConfigs: () => void;
  version: string;
  update: UpdateStatus | null;
  detailsPref: DetailsPref;
  onDetailsPrefChange: (value: DetailsPref) => void;
  bindings: Bindings;
  onBindingsChange: (value: Bindings) => void;
  accountName: string;
  onAccountNameChange: (value: string) => void;
  showContainers: boolean;
  onShowContainersChange: (value: boolean) => void;
  showGitStatus: boolean;
  toolbarPref: ToolbarPref;
  onToolbarPrefChange: (value: ToolbarPref) => void;
  worktreeDefault: boolean;
  onWorktreeDefaultChange: (value: boolean) => void;
  focusHud: boolean;
  onFocusHudChange: (value: boolean) => void;
  subagentsView: SubagentsView;
  onSubagentsViewChange: (value: SubagentsView) => void;
  onShowGitStatusChange: (value: boolean) => void;
  shellIntegration: boolean;
  onShellIntegrationChange: (value: boolean) => void;
  startup: StartupMode;
  onStartupChange: (value: StartupMode) => void;
  richInputPref: RichInputPref;
  onRichInputPrefChange: (value: RichInputPref) => void;
  richInputRegexInvalid: boolean;
  editor: string;
  onEditorChange: (value: string) => void;
  reviewAgent: string;
  onReviewAgentChange: (value: string) => void;
  /** R2: "Abrir" e "Nova sessão no daemon" no detalhe do Host. */
  remote?: { hereIds: ReadonlySet<string>; onOpen: (hostId: string, id: string | null) => void };
  /** Perfis: "Nova sessão neste perfil" e "Entrar" abrem sessão, coisa do `App`. */
  profileActions?: ProfileActions;
}

type RichInputToggle = {
  field: keyof Omit<RichInputPref, "version" | "agentRegex" | "submitWithCtrlEnter" | "showOnMatch">;
  label: string;
  hint?: string;
};

/** Caixa de prompt: os do quadro primeiro (o "Enviar com" vai depois do primeiro). */
const COMPOSER_TOGGLES: RichInputToggle[] = [
  { field: "autoShow", label: "cfgAutoShow", hint: "cfgAutoShowHint" },
  { field: "warnOnSensitivePrompt", label: "cfgWarnKey", hint: "cfgWarnKeyHint" },
  { field: "autoOpenOnStart", label: "richInputAutoOpen" },
  { field: "autoDismiss", label: "richInputAutoDismiss" },
];

/** O nome do quadro para as espécies de aviso que ele mostra. */
const NOTIFY_LABELS: Record<string, string> = {
  request: "cfgNotifyRequest",
  done: "cfgNotifyDone",
};

/** "Quando tocar" do quadro. */
const SOUND_WHEN: { value: SoundWhen; label: string }[] = [
  { value: "off", label: "cfgSoundNever" },
  { value: "need", label: "cfgSoundOnRequests" },
  { value: "all", label: "cfgSoundAlways" },
];

/** Os três tamanhos do quadro; outro valor (do config.toml) aparece como px. */
/** Entrelinha do terminal em % da fonte; o config aceita de 100 a 160. */
const LINE_HEIGHTS = [100, 110, 120, 130, 140];

const TEXT_SIZES = [
  { value: 12, label: "cfgSizeSmall" },
  { value: 13, label: "cfgSizeMedium" },
  { value: 15, label: "cfgSizeLarge" },
];

const MAC_SOUNDS = ["Ping", "Glass", "Submarine", "Hero", "Funk", "Blow"];

/**
 * Aviso do sistema por espécie de evento.
 *
 * Lê e grava a própria preferência em vez de subir por prop: quem consome estes
 * valores é o core, na hora de notificar — nenhuma outra parte do React precisa
 * saber deles, e passá-los pelo `App` só somaria plumbing.
 */
function NotifyPrefs() {
  const { t } = useTranslation();
  // "Permitidos": o que o sistema diz agora (o core pergunta ao macOS).
  const [permission, setPermission] = useState<NotifyPermission | null>(null);
  useEffect(() => {
    void notificationPermission()
      .then(setPermission)
      .catch(() => {});
  }, []);
  // O estado nasce nos defaults de fábrica, e não vazio: entre a montagem e a
  // resposta do `getPref` a linha já aparece, e uma espécie que nasce desligada
  // não pode piscar ligada nesse intervalo.
  const [enabled, setEnabled] = useState<Record<string, boolean>>(() =>
    Object.fromEntries(NOTIFY_KINDS.map((k) => [k.id, k.defaultEnabled])),
  );
  const [sounds, setSounds] = useState<SoundByKind>(DEFAULT_SOUNDS);

  useEffect(() => {
    for (const kind of NOTIFY_KINDS) {
      void getPref(kind.enabledKey)
        .then((v) =>
          setEnabled((prev) => ({
            ...prev,
            [kind.id]: notifyEnabled(v, kind.defaultEnabled),
          })),
        )
        .catch(() => {});
      void getPref(kind.soundKey)
        .then((v) =>
          // Ausente é "nunca escolhi": a UI mostra o som de fábrica, que é o
          // que o core vai tocar.
          setSounds((prev) => ({ ...prev, [kind.id]: v ?? kind.defaultSound })),
        )
        .catch(() => {});
    }
  }, []);

  // Quadro: um par só ("Quando tocar" + "Qual som"), gravado no som de cada
  // espécie, que é o que o core lê.
  const choice = soundChoice(sounds);
  const saveSounds = (when: SoundWhen, sound: string) => {
    const next = soundsFor(when, sound);
    setSounds(next);
    for (const kind of NOTIFY_KINDS) {
      void setPref(kind.soundKey, next[kind.id]).catch(() => {});
    }
  };

  return (
    <>
      <SettingGroup title={t("cfgGroupWhen")}>
        {NOTIFY_KINDS.map((kind) => {
          const label = NOTIFY_LABELS[kind.id] ?? kind.label;
          return (
            <SettingLine key={kind.id} label={t(label)} hint={t(`${label}Hint`)}>
              <Switch
                checked={enabled[kind.id] ?? kind.defaultEnabled}
                aria-label={t(label)}
                onCheckedChange={(c) => {
                  setEnabled((prev) => ({ ...prev, [kind.id]: c }));
                  void setPref(kind.enabledKey, c ? "on" : "off").catch(() => {});
                }}
              />
            </SettingLine>
          );
        })}
      </SettingGroup>
      {IS_MAC && (
        <SettingGroup title={t("cfgGroupSound")}>
          <SettingLine label={t("cfgSoundWhen")}>
            <SettingSegment
              label={t("cfgGroupSound")}
              options={SOUND_WHEN.map((o) => ({ value: o.value, label: t(o.label) }))}
              value={choice.when}
              onChange={(v) => saveSounds(v, choice.sound)}
            />
          </SettingLine>
          <SettingLine label={t("cfgSoundWhich")}>
            <SettingButton
              tone="ghost"
              icon={<Play size={16} />}
              onClick={() => void previewNotifySound(choice.sound).catch(() => {})}
            >
              {t("cfgListen")}
            </SettingButton>
            <Select
              value={choice.sound}
              onChange={(v) => saveSounds(choice.when === "off" ? "need" : choice.when, v)}
              className={SETTING_FIELD}
              options={MAC_SOUNDS.map((name) => ({ value: name, label: name }))}
            />
          </SettingLine>
        </SettingGroup>
      )}
      {IS_MAC && (
        <SettingGroup title={t("cfgGroupOutside")}>
          <SettingLine
            label={t("cfgMacos")}
            hint={permission ? `${t(`notifyPerm_${permission}`)} ${t("cfgMacosHint")}` : t("cfgMacosHint")}
          >
            <SettingButton
              tone="ghost"
              icon={<Bell size={16} />}
              onClick={() =>
                void testNotification(t("notifyTestTitle"), t("notifyTestBody")).catch((e) =>
                  toastError(t("notifyTestFailed"), e),
                )
              }
            >
              {t("notifyTest")}
            </SettingButton>
            <SettingButton onClick={() => void openNotificationSettings().catch(() => {})}>
              {t("notifyMacosOpen")}
            </SettingButton>
          </SettingLine>
        </SettingGroup>
      )}
    </>
  );
}

/** Versão (com a busca de atualização), diagnóstico e links. */
function AboutSection({ version, update }: { version: string; update: UpdateStatus | null }) {
  const { t, i18n } = useTranslation();
  const [info, setInfo] = useState<BuildInfo | null>(null);
  const [copied, setCopied] = useState(false);
  // O resultado de "Procurar atualização" vale mais que o do boot: é mais novo.
  const [checked, setChecked] = useState<UpdateStatus | null | undefined>(undefined);
  const [checking, setChecking] = useState(false);
  const current = checked === undefined ? update : checked;
  const [diagMode, setDiagMode] = useState(false);

  useEffect(() => {
    void diagnosticModeGet()
      .then(setDiagMode)
      .catch(() => {});
  }, []);

  useEffect(() => {
    let alive = true;
    void appBuildInfo()
      .then((value) => {
        if (alive) setInfo(value);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 2000);
    return () => clearTimeout(timer);
  }, [copied]);

  const check = () => {
    setChecking(true);
    void updateCheck()
      .then(setChecked)
      .catch((e) => toastError(t("updateCheckFailed"), e))
      .finally(() => setChecking(false));
  };

  const copy = () => {
    if (!info) return;
    void writeClipboardText(formatDiagnostics(info, i18n.language))
      .then(() => setCopied(true))
      .catch(() => {});
  };

  const open = (href: string) => void openExternalUrl(href).catch(() => {});
  const build = info?.commit || `${version || "—"} (${import.meta.env.DEV ? "dev" : "release"})`;

  return (
    <>
      <SettingGroup title={t("version")}>
        <SettingLine
          label={`TYBA ${version || "—"}`}
          hint={current ? t("updateAvailable", { version: current.info.version }) : t("cfgUpToDate")}
        >
          <SettingButton icon={<ArrowClockwise size={16} />} disabled={checking} onClick={check}>
            {checking ? t("updateChecking") : t("cfgCheckUpdate")}
          </SettingButton>
          <SettingButton
            tone="ghost"
            icon={current ? <DownloadSimple size={16} /> : undefined}
            className={current ? "text-tyba-violet" : ""}
            onClick={() => open(changelogUrl(i18n.language))}
          >
            {t("updateOpenChangelog")}
          </SettingButton>
        </SettingLine>
        <SettingLine
          label={t("aboutDiagnostics")}
          hint={
            <Trans
              i18nKey="cfgDiagHint"
              values={{ build, platform: info ? platformLabel(info) : "—" }}
              components={{
                commit: info?.commit ? (
                  <button
                    type="button"
                    onClick={() => open(commitUrl(info.commit))}
                    aria-label={t("aboutOpenLink", { target: info.commit })}
                    className="font-mono hover:text-tyba-text"
                  />
                ) : (
                  <span />
                ),
              }}
            />
          }
        >
          {copied && (
            <span role="status" className="text-[13px] font-semibold text-tyba-green">
              {t("aboutCopied")}
            </span>
          )}
          <SettingButton
            tone="ghost"
            icon={<Copy size={16} />}
            disabled={!info}
            onClick={copy}
            aria-label={t("aboutCopyDiagnostics")}
          >
            {t("cfgCopy")}
          </SettingButton>
        </SettingLine>
        <SettingLine label={t("cfgDiagMode")} hint={t("cfgDiagModeHint")}>
          {diagMode && (
            <SettingButton
              tone="ghost"
              icon={<FolderOpen size={16} />}
              onClick={() => void diagnosticRevealLogs().catch((e) => toastError(t("cfgDiagOpenLogs"), e))}
            >
              {t("cfgDiagOpenLogs")}
            </SettingButton>
          )}
          <Switch
            checked={diagMode}
            aria-label={t("cfgDiagMode")}
            onCheckedChange={(c) => {
              const prev = diagMode;
              setDiagMode(c);
              void diagnosticModeSet(c).catch(() => setDiagMode(prev));
            }}
          />
        </SettingLine>
      </SettingGroup>
      <SettingGroup title={t("cfgGroupProject")}>
        <SettingLine label={t("cfgOpenSource", { license: LICENSE_NAME })} hint="github.com/tybadev/tyba-terminal">
          <SettingButton tone="ghost" onClick={() => open(LICENSE_URL)}>
            {t("aboutLicense")}
          </SettingButton>
          <SettingButton tone="ghost" onClick={() => open(REPO_URL)}>
            {t("cfgOpen")}
          </SettingButton>
        </SettingLine>
        <SettingLine label={t("aboutDocs")} hint="docs.tyba.dev">
          <SettingButton tone="ghost" onClick={() => open(docsUrl(i18n.language))}>
            {t("cfgOpen")}
          </SettingButton>
        </SettingLine>
        <SettingLine label={t("aboutWhatChanged")} hint="changelog">
          <SettingButton tone="ghost" onClick={() => open(changelogUrl(i18n.language))}>
            {t("cfgOpen")}
          </SettingButton>
        </SettingLine>
      </SettingGroup>
    </>
  );
}

function TextField({
  value,
  placeholder,
  onCommit,
  ariaLabel,
  className = "",
}: {
  value: string;
  placeholder: string;
  onCommit: (value: string) => void;
  ariaLabel: string;
  className?: string;
}) {
  const [draft, setDraft] = useState(value);
  useEffect(() => setDraft(value), [value]);
  return (
    // O campo do Muriki; no claro, 40px, 0 12 0 16 e 14px como o quadro.
    <Input
      value={draft}
      placeholder={placeholder}
      aria-label={ariaLabel}
      onChange={(e) => setDraft(e.target.value)}
      onBlur={() => onCommit(draft.trim())}
      onKeyDown={(e) => {
        if (e.key === "Enter") (e.target as HTMLInputElement).blur();
      }}
      className={cn(
        SETTING_FIELD,
        "pl-[var(--tyba-mk-field-pl,12px)] text-[length:var(--tyba-mk-field-size,13px)]",
        className,
      )}
    />
  );
}

function ShortcutRow({
  action,
  combo,
  onRebind,
}: {
  action: KeyAction;
  combo: string;
  onRebind: (combo: string) => void;
}) {
  const { t } = useTranslation();
  const [listening, setListening] = useState(false);

  useEffect(() => {
    if (!listening) return;
    captureState.active = true;
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") {
        setListening(false);
        return;
      }
      const next = comboOf(e);
      if (next) {
        onRebind(next);
        setListening(false);
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => {
      captureState.active = false;
      window.removeEventListener("keydown", onKey, true);
    };
  }, [listening, onRebind]);

  return (
    <SettingLine label={t(ACTION_LABEL_KEYS[action])}>
      <button
        type="button"
        onClick={() => setListening(true)}
        className={`flex h-[30px] items-center gap-1 rounded-[8px] px-2 text-[12px] transition-colors ${
          listening
            ? "font-mono text-tyba-blue shadow-[inset_0_0_0_1px_var(--tyba-blue)]"
            : "hover:bg-tyba-hover"
        }`}
      >
        {listening ? (
          t("pressKeys")
        ) : combo ? (
          <Shortcut combo={combo} />
        ) : (
          <span className="text-tyba-text-faint">{t("shortcutUnbound")}</span>
        )}
      </button>
    </SettingLine>
  );
}

export function SettingsView({
  onClose,
  initialSection,
  onOpenConfig,
  launchConfigs,
  onApplyLaunchConfig,
  onEditLaunchConfig,
  onDeleteLaunchConfig,
  onNewLaunchConfig,
  onRefreshLaunchConfigs,
  version,
  update,
  detailsPref,
  onDetailsPrefChange,
  bindings,
  onBindingsChange,
  accountName,
  onAccountNameChange,
  showContainers,
  onShowContainersChange,
  showGitStatus,
  toolbarPref,
  onToolbarPrefChange,
  worktreeDefault,
  onWorktreeDefaultChange,
  focusHud,
  onFocusHudChange,
  subagentsView,
  onSubagentsViewChange,
  onShowGitStatusChange,
  shellIntegration,
  onShellIntegrationChange,
  startup,
  onStartupChange,
  richInputPref,
  onRichInputPrefChange,
  richInputRegexInvalid,
  editor,
  onEditorChange,
  reviewAgent,
  onReviewAgentChange,
  remote,
  profileActions,
}: Props) {
  const { t, i18n } = useTranslation();
  // O SSH de antes mora em Integrações › Hosts SSH.
  const toSection = (s: Section | "ssh"): Section => (s === "ssh" ? "integrations" : s);
  const [section, setSection] = useState<Section>(initialSection ? toSection(initialSection) : "general");
  useEffect(() => {
    if (initialSection) setSection(toSection(initialSection));
  }, [initialSection]);
  const [railCollapsed, setRailCollapsed] = useState(false);
  const [configPath, setConfigPath] = useState<string | null>(null);
  const [dockerUp, setDockerUp] = useState<boolean | null>(null);
  const [filesInTyba, setFilesInTyba] = useState(fileLinksEnabled);
  useEffect(() => {
    if (section !== "integrations" || !showContainers) return;
    void dockerAvailable()
      .then(setDockerUp)
      .catch(() => setDockerUp(false));
  }, [section, showContainers]);
  const [query, setQuery] = useState("");
  const contentRef = useRef<HTMLDivElement>(null);
  const searchEntries = useMemo(
    () =>
      SECTIONS.flatMap(({ id }) =>
        searchKeys()[id].map((key) => ({
          section: id,
          label: t(key, { combo: formatCombo(bindings.panel), license: LICENSE_NAME, name: "" }),
          // Sem as marcações do `<Trans>` (`<file>…</file>`): a busca mostra texto.
          hint: i18n.exists(`${key}Hint`)
            ? t(`${key}Hint`, { combo: formatCombo(bindings.richInput) }).replace(/<\/?[a-z]+>/g, "")
            : undefined,
        })),
      ),
    [t, i18n, bindings.panel, bindings.richInput],
  );
  const results = useMemo(() => searchSettings(searchEntries, query), [searchEntries, query]);
  // Da busca para a linha: troca de seção e, depois de ela desenhar, rola até
  // o texto e acende a linha por um instante.
  const goToSetting = (section: Section, label: string) => {
    setQuery("");
    setSection(section);
    requestAnimationFrame(() => {
      const root = contentRef.current;
      if (!root) return;
      const hit = Array.from(root.querySelectorAll<HTMLElement>("p, span, label, button, h2")).find(
        (el) => el.childElementCount === 0 && el.textContent?.trim() === label.trim(),
      );
      const row = (hit?.closest("[data-setting-row]") as HTMLElement | null) ?? hit;
      if (!row) return;
      row.scrollIntoView({ block: "center" });
      row.classList.add("tyba-setting-flash");
      window.setTimeout(() => row.classList.remove("tyba-setting-flash"), 1200);
    });
  };
  useEffect(() => {
    void userConfigPath()
      .then(setConfigPath)
      .catch(() => {});
  }, []);
  // A lista de seções sempre abre aberta, com os nomes (dono, 2026-11-20);
  // recolher vale só enquanto a tela está aberta, sem preferência gravada
  // (lida depois da montagem, ela fazia a lista piscar de aberta a fechada).
  const toggleRail = () => setRailCollapsed((was) => !was);
  // Esc fecha, como nas outras telas cheias — a não ser que o foco esteja
  // num campo (aí o Esc é dele) ou gravando um atalho.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || captureState.active) return;
      const el = document.activeElement;
      if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) return;
      onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  useEffect(() => {
    if (section !== "agents") return;
    onRefreshLaunchConfigs();
  }, [section, onRefreshLaunchConfigs]);
  const [mode, setMode] = useState<ThemeMode>(getThemeMode);
  const [themes, setThemes] = useState<Theme[]>([]);
  const [editors, setEditors] = useState<EditorInfo[]>([]);
  useEffect(() => {
    void listEditors()
      .then(setEditors)
      .catch(() => setEditors([]));
  }, []);
  const editorPath = editors.find((e) => e.id === editor)?.path ?? null;

  const [themeState, setThemeState] = useState<ThemeState | null>(null);
  const [defaultDir, setDefaultDir] = useState("");
  const [fontSize, setFontSize] = useState(13);
  const [lineHeight, setLineHeight] = useState(getDefaultLineHeight);
  const [uiFont, setUiFontState] = useState<UiFont>(getUiFont);
  const [terminalFont, setTerminalFontState] = useState<TerminalFont>(getTerminalFont);
  const [uiScale, setUiScaleState] = useState<UiScale>(getUiScale);
  const [effBase, setEffBase] = useState(getEffectiveBase);

  useEffect(() => onUiFontChange(setUiFontState), []);
  useEffect(() => onUiScaleChange(setUiScaleState), []);
  // O tamanho pode mudar por fora (edição do ~/.tyba/config.toml).
  useEffect(() => {
    const sync = () => setFontSize(getDefaultFontSize());
    window.addEventListener(FONT_SIZE_EVENT, sync);
    return () => window.removeEventListener(FONT_SIZE_EVENT, sync);
  }, []);
  useEffect(() => onEffectiveBaseChange(() => setEffBase(getEffectiveBase())), []);

  const refresh = useCallback(() => {
    void listThemes().then(setThemes).catch(() => {});
    void getThemeState().then(setThemeState).catch(() => {});
  }, []);

  useEffect(() => {
    refresh();
    void getPref("pref.default_session_dir")
      .then((v) => setDefaultDir(v ?? ""))
      .catch(() => {});
    void getPref("pref.code.font_size")
      .then((v) => {
        const n = Number(v);
        if (n >= 10 && n <= 20) setFontSize(n);
      })
      .catch(() => {});
    const offMode = onThemeModeChange(setMode);
    let unlisten: (() => void) | null = null;
    void onThemeChanged((state) => setThemeState(state)).then((un) => {
      unlisten = un;
    });
    return () => {
      offMode();
      unlisten?.();
    };
  }, [refresh]);

  const commitDefaultDir = useCallback((dir: string) => {
    setDefaultDir(dir);
    void setPref("pref.default_session_dir", dir).catch(() => {});
  }, []);

  const chooseDefaultDir = async () => {
    const dir = await openFileDialog({ directory: true, multiple: false });
    if (typeof dir === "string") commitDefaultDir(dir);
  };

  const changeLineHeight = (percent: number) => {
    setLineHeight(percent / 100);
    setDefaultLineHeight(percent / 100);
    void setPref("pref.code.line_height", String(percent)).catch(() => {});
  };

  const changeFontSize = (size: number) => {
    setFontSize(size);
    // O anúncio vem de dentro do `setDefaultFontSize` — ele é a fonte única.
    setDefaultFontSize(size);
    void setPref("pref.code.font_size", String(size)).catch(() => {});
  };

  const importTheme = async () => {
    const path = await openFileDialog({
      multiple: false,
      // O tema de cor do VS Code ou o do TYBA: o core reconhece qual é.
      filters: [{ name: t("themeImportFilter"), extensions: ["json", "jsonc"] }],
    });
    if (typeof path !== "string") return;
    try {
      await importThemeCmd(path);
      refresh();
    } catch (error) {
      toastError(t("themeImportFailedTitle"), error);
    }
  };

  const current = SECTIONS.find((item) => item.id === section) ?? SECTIONS[0];
  const searching = query.trim().length > 0;
  const lineHeightPercent = Math.round(lineHeight * 100);
  const lineHeightOptions = [
    ...LINE_HEIGHTS,
    ...(LINE_HEIGHTS.includes(lineHeightPercent) ? [] : [lineHeightPercent]),
  ].map((p) => ({
    value: String(p),
    label: (p / 100).toLocaleString(i18n.language, { minimumFractionDigits: 1 }),
  }));
  const sizeOptions = [
    ...TEXT_SIZES.map((s) => ({ value: String(s.value), label: t(s.label) })),
    ...(TEXT_SIZES.some((s) => s.value === fontSize) ? [] : [{ value: String(fontSize), label: `${fontSize}px` }]),
  ];
  const reviewChoice = reviewAgent === "claude" || reviewAgent === "codex" ? reviewAgent : "custom";

  const search = (
    // Sem par no quadro (a lista do quadro não tem busca): o Input do Muriki,
    // na altura de 32px que cabe na coluna de 208px.
    <Input
      icon={<MagnifyingGlass size={14} />}
      className="h-8 px-2.5 text-[12.5px]"
      value={query}
      onChange={(e) => setQuery(e.target.value)}
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.preventDefault();
          setQuery("");
          (e.target as HTMLInputElement).blur();
        }
        if (e.key === "Enter" && results[0]) {
          goToSetting(results[0].section, results[0].label);
        }
      }}
      placeholder={t("cfgSearch")}
      aria-label={t("settingsSearch")}
    />
  );

  return (
    <div className="flex min-h-0 flex-1 text-tyba-text" style={{ background: "var(--tyba-settings-bg, var(--tyba-field))" }}>
      <div ref={contentRef} className="tyba-settings min-h-0 min-w-0 flex-1 overflow-y-auto px-14 pt-9 pb-12">
        {/* A coluna fica no meio do espaço livre, e a lista de seções colada
            na borda direita (dono, 2026-11-19: em janela larga a coluna
            presa à esquerda deixava um vazio enorme). */}
        <div className="mx-auto max-w-[680px]">
          <div className="flex items-end justify-between gap-6">
            <div className="min-w-0">
              <h1 className="m-0 text-[28px] leading-[34px] font-bold tracking-[-.025em]">
                {searching ? t("settings") : t(current.label)}
              </h1>
              <p className="mt-1.5 mb-0 text-[14px] leading-[21px] text-tyba-text-muted">
                {searching ? t("settingsSearchResults", { count: results.length }) : t(current.sub)}
              </p>
            </div>
            {!searching && section === "appearance" && (
              <SettingSegment<ThemeMode>
                label={t("colorMode")}
                options={[
                  { value: "light", label: t("themeLight") },
                  { value: "dark", label: t("themeDark") },
                  { value: "system", label: t("themeSystem") },
                ]}
                value={mode}
                onChange={setThemeMode}
              />
            )}
          </div>

          {searching && (
            <div className="mt-6 flex flex-col">
              {results.length === 0 && (
                <span className="py-3 text-[13px] text-tyba-text-faint">{t("settingsSearchEmpty")}</span>
              )}
              {results.map((r) => (
                <button
                  key={`${r.section}:${r.label}`}
                  type="button"
                  onClick={() => goToSetting(r.section, r.label)}
                  className="flex flex-col gap-0.5 border-b border-[var(--tyba-line)] py-[13px] text-left last:border-b-0 hover:text-tyba-blue"
                >
                  <span className="text-[14px] leading-5 font-semibold">
                    {r.label}
                    <span className="text-[12.5px] font-normal text-tyba-text-faint">
                      {" "}
                      · {t(SECTIONS.find((x) => x.id === r.section)?.label ?? "")}
                    </span>
                  </span>
                  {r.hint && (
                    <span className="line-clamp-2 max-w-[420px] text-[13px] leading-[19px] text-tyba-text-muted">
                      {r.hint}
                    </span>
                  )}
                </button>
              ))}
            </div>
          )}

          {!searching && section === "general" && (
            <>
              <SettingGroup title={t("cfgGroupYou")}>
                <SettingLine label={t("cfgName")} hint={t("cfgNameHint")}>
                  <TextField
                    value={accountName}
                    placeholder={t("accountNamePlaceholder")}
                    onCommit={onAccountNameChange}
                    ariaLabel={t("cfgName")}
                  />
                </SettingLine>
                <SettingLine label={t("language")}>
                  <Select
                    value={i18n.language}
                    onChange={(v) => setLanguage(v as LanguageCode)}
                    className={SETTING_FIELD}
                    options={LANGUAGES.map((l) => ({ value: l.code, label: l.label }))}
                  />
                </SettingLine>
              </SettingGroup>
              <SettingGroup title={t("cfgGroupOnOpen")}>
                <SettingLine label={t("cfgStartup")} hint={t("cfgStartupHint")}>
                  <SettingSegment<StartupMode>
                    label={t("cfgStartup")}
                    options={[
                      { value: "resume", label: t("cfgStartupResume") },
                      { value: "keep_layout", label: t("startupKeepLayout") },
                      { value: "fresh", label: t("cfgStartupFresh") },
                    ]}
                    value={startup}
                    onChange={(value) => onStartupChange(parseStartupMode(value))}
                  />
                </SettingLine>
                <SettingLine label={t("cfgSessionDir")} hint={t("cfgSessionDirHint")}>
                  <TextField
                    value={defaultDir}
                    placeholder="~"
                    onCommit={commitDefaultDir}
                    ariaLabel={t("cfgSessionDir")}
                  />
                  <SettingButton
                    tone="ghost"
                    className="px-2.5"
                    onClick={() => void chooseDefaultDir()}
                    aria-label={t("chooseFolder")}
                    icon={<FolderOpen size={16} />}
                  />
                </SettingLine>
              </SettingGroup>
            </>
          )}

          {!searching && section === "appearance" && (
            <>
              <ThemePicker
                themes={themes}
                state={themeState}
                mode={mode}
                effectiveBase={effBase}
                fontSize={fontSize}
                footer={toolbarPref.enabled}
                onImport={() => void importTheme()}
                onHowTo={() => void openExternalUrl(themeDocsUrl(i18n.language)).catch(() => {})}
              />
              <SettingGroup title={t("cfgGroupText")}>
                {/* Quadro: a fonte do terminal e o tamanho, nessa ordem; a da
                    interface (escolha do app que o quadro não tem) vem depois. */}
                <SettingLine label={t("cfgFont")} hint={t("cfgTerminalFontHint")}>
                  <Select
                    value={terminalFont}
                    onChange={(v) => {
                      const next = parseTerminalFont(v);
                      setTerminalFontState(next);
                      setTerminalFont(next);
                    }}
                    className={SETTING_FIELD}
                    options={TERMINAL_FONTS.map((f) => ({ value: f, label: t(`cfgTerminalFont_${f}`) }))}
                  />
                </SettingLine>
                <SettingLine label={t("cfgSize")}>
                  <SettingSegment
                    label={t("cfgSize")}
                    options={sizeOptions}
                    value={String(fontSize)}
                    onChange={(v) => changeFontSize(Number(v))}
                  />
                </SettingLine>
                <SettingLine label={t("cfgLineHeight")} hint={t("cfgLineHeightHint")}>
                  <SettingSegment
                    label={t("cfgLineHeight")}
                    options={lineHeightOptions}
                    value={String(lineHeightPercent)}
                    onChange={(v) => changeLineHeight(Number(v))}
                  />
                </SettingLine>
                <SettingLine label={t("cfgUiFont")} hint={t("cfgFontHint")}>
                  <Select
                    value={uiFont}
                    onChange={(v) => setUiFont(v as UiFont)}
                    className={SETTING_FIELD}
                    options={UI_FONTS.map((f) => ({ value: f, label: UI_FONT_LABELS[f] }))}
                  />
                </SettingLine>
                <SettingLine label={t("cfgUiScale")} hint={t("cfgUiScaleHint")}>
                  <SettingSegment
                    label={t("cfgUiScale")}
                    options={UI_SCALES.map((s) => ({ value: String(s), label: `${s}%` }))}
                    value={String(uiScale)}
                    onChange={(v) => setUiScale(parseUiScale(v))}
                  />
                </SettingLine>
              </SettingGroup>
              <SettingGroup title={t("cfgGroupSidebar")}>
                <SettingLine label={t("cfgGitStatus")} hint={t("cfgGitStatusHint")}>
                  <Switch
                    checked={showGitStatus}
                    onCheckedChange={onShowGitStatusChange}
                    aria-label={t("cfgGitStatus")}
                  />
                </SettingLine>
                <SettingLine label={t("sidebarDetails")}>
                  <Switch
                    checked={detailsPref === "on"}
                    onCheckedChange={(c) => onDetailsPrefChange(c ? "on" : "off")}
                    aria-label={t("sidebarDetails")}
                  />
                </SettingLine>
                <SettingLine label={t("cfgFooter")} hint={t("cfgFooterHint")}>
                  <Switch
                    checked={toolbarPref.enabled}
                    onCheckedChange={(c) => onToolbarPrefChange({ ...toolbarPref, enabled: c })}
                    aria-label={t("cfgFooter")}
                  />
                </SettingLine>
                {toolbarPref.enabled && (
                  <SettingLine
                    label={t("cfgFooterArrange")}
                    hint={t("cfgFooterArrangeHint")}
                    below={<ToolbarChipsEditor pref={toolbarPref} onChange={onToolbarPrefChange} />}
                  >
                    <SettingButton
                      tone="ghost"
                      icon={<ArrowClockwise size={16} />}
                      onClick={() => onToolbarPrefChange({ ...DEFAULT_TOOLBAR, enabled: toolbarPref.enabled })}
                    >
                      {t("chipsEditorReset")}
                    </SettingButton>
                  </SettingLine>
                )}
              </SettingGroup>
              <SettingGroup title={t(IS_MAC ? "cfgGroupIconMac" : "appIconSection")}>
                <AppIconPicker />
              </SettingGroup>
            </>
          )}

          {!searching && section === "terminal" && (
            <ShellSettings
              lineRows={
                <SettingLine label={t("cfgZsh")} hint={t("cfgZshHint")}>
                  <Switch
                    checked={shellIntegration}
                    onCheckedChange={onShellIntegrationChange}
                    aria-label={t("cfgZsh")}
                  />
                </SettingLine>
              }
            />
          )}

          {!searching && section === "agents" && (
            <>
              <SettingGroup title={t("cfgGroupComposer")}>
                {COMPOSER_TOGGLES.slice(0, 1).map(({ field, label, hint }) => (
                  <SettingLine
                    key={field}
                    label={t(label)}
                    hint={hint ? t(hint, { combo: formatCombo(bindings.richInput) }) : undefined}
                  >
                    <Switch
                      checked={richInputPref[field]}
                      aria-label={t(label)}
                      onCheckedChange={(c) => onRichInputPrefChange({ ...richInputPref, [field]: c })}
                    />
                  </SettingLine>
                ))}
                <SettingLine
                  label={t("cfgSendWith")}
                  hint={richInputPref.submitWithCtrlEnter ? t("cfgSendCtrlEnterHint") : t("cfgSendEnterHint")}
                >
                  <SettingSegment
                    label={t("cfgSendWith")}
                    options={[
                      { value: "enter", label: "Enter" },
                      { value: "ctrl", label: "Ctrl Enter" },
                    ]}
                    value={richInputPref.submitWithCtrlEnter ? "ctrl" : "enter"}
                    onChange={(v) => onRichInputPrefChange({ ...richInputPref, submitWithCtrlEnter: v === "ctrl" })}
                  />
                </SettingLine>
                {COMPOSER_TOGGLES.slice(1).map(({ field, label, hint }) => (
                  <SettingLine key={field} label={t(label)} hint={hint ? t(hint) : undefined}>
                    <Switch
                      checked={richInputPref[field]}
                      aria-label={t(label)}
                      onCheckedChange={(c) => onRichInputPrefChange({ ...richInputPref, [field]: c })}
                    />
                  </SettingLine>
                ))}
              </SettingGroup>
              <SettingGroup title={t("cfgGroupDetect")}>
                <SettingLine
                  label={t("cfgAgentCommands")}
                  hint={richInputRegexInvalid ? t("richInputRegexInvalid") : t("cfgAgentCommandsHint")}
                >
                  {/* Quadro: a lista de comandos, não a regex. A regex que não é
                      lista simples aparece crua e continua editável. */}
                  <TextField
                    value={
                      agentCommandsFromRegex(richInputPref.agentRegex) ?? richInputPref.agentRegex
                    }
                    placeholder="claude, codex, gemini"
                    onCommit={(v) =>
                      onRichInputPrefChange({ ...richInputPref, agentRegex: agentRegexFromCommands(v) })
                    }
                    ariaLabel={t("cfgAgentCommands")}
                  />
                </SettingLine>
                <SettingLine label={t("richInputShowOnMatch")} hint={t("richInputShowOnMatchHint")}>
                  <Switch
                    checked={richInputPref.showOnMatch}
                    aria-label={t("richInputShowOnMatch")}
                    onCheckedChange={(c) => onRichInputPrefChange({ ...richInputPref, showOnMatch: c })}
                  />
                </SettingLine>
                <SettingLine label={t("worktreeDefaultPref")} hint={t("worktreeDefaultHint")}>
                  <Switch
                    checked={worktreeDefault}
                    onCheckedChange={onWorktreeDefaultChange}
                    aria-label={t("worktreeDefaultPref")}
                  />
                </SettingLine>
                <SettingLine label={t("cfgFocusHud")} hint={t("cfgFocusHudHint")}>
                  <Switch
                    checked={focusHud}
                    onCheckedChange={onFocusHudChange}
                    aria-label={t("cfgFocusHud")}
                  />
                </SettingLine>
                <SettingLine label={t("cfgSubagentsView")} hint={t("cfgSubagentsViewHint")}>
                  <SettingSegment<SubagentsView>
                    label={t("cfgSubagentsView")}
                    options={[
                      { value: "dock", label: t("cfgSubagentsViewDock") },
                      { value: "window", label: t("cfgSubagentsViewWindow") },
                    ]}
                    value={subagentsView}
                    onChange={onSubagentsViewChange}
                  />
                </SettingLine>
              </SettingGroup>
              <SettingGroup title={t("cfgGroupReview")}>
                <SettingLine label={t("cfgReviewer")} hint={t("cfgReviewerHint")}>
                  <SettingSegment
                    label={t("cfgReviewer")}
                    options={[
                      { value: "claude", label: "Claude Code" },
                      { value: "codex", label: "Codex" },
                      { value: "custom", label: t("cfgReviewerCustom") },
                    ]}
                    value={reviewChoice}
                    onChange={(v) => onReviewAgentChange(v === "custom" ? "" : v)}
                  />
                </SettingLine>
                {reviewChoice === "custom" && (
                  <SettingLine label={t("reviewAgentCustomCommand")} hint={t("reviewAgentCustomHint")}>
                    <TextField
                      value={reviewAgent}
                      placeholder="claude --model opus"
                      onCommit={onReviewAgentChange}
                      ariaLabel={t("reviewAgentCustomCommand")}
                      className="font-mono text-[12.5px]"
                    />
                  </SettingLine>
                )}
              </SettingGroup>
              <SettingGroup title={t("cfgGroupLaunch")}>
                {launchConfigs.length === 0 && <SettingNote>{t("launchNoConfigs")}</SettingNote>}
                {launchConfigs.map((config) => (
                  <SettingLine
                    key={config.id}
                    label={config.name}
                    hint={launchHint(config, t)}
                  >
                    <SettingButton tone="ghost" icon={<Play size={16} />} onClick={() => onApplyLaunchConfig(config.id)}>
                      {t("launchOpen")}
                    </SettingButton>
                    <SettingButton tone="ghost" icon={<PenNib size={16} />} onClick={() => onEditLaunchConfig(config.id)}>
                      {t("launchEdit")}
                    </SettingButton>
                    <SettingButton
                      tone="ghost"
                      className="px-2.5 hover:text-tyba-red"
                      aria-label={t("launchDelete")}
                      icon={<Trash size={16} />}
                      onClick={() => onDeleteLaunchConfig(config.id)}
                    />
                  </SettingLine>
                ))}
                <SettingLine>
                  <SettingButton icon={<Plus size={16} />} onClick={onNewLaunchConfig}>
                    {t("cfgLaunchNew")}
                  </SettingButton>
                </SettingLine>
              </SettingGroup>
            </>
          )}

          {!searching && section === "profiles" && <ProfilesSection actions={profileActions} />}
          {!searching && section === "permissions" && <PermissionsSection />}

          {!searching && section === "notifications" && <NotifyPrefs />}

          {!searching && section === "integrations" && (
            <>
              <SettingGroup title={t("cfgGroupConnected")}>
                <ClaudePluginSetting />
                <SettingLine label={t("cfgDocker")} hint={t("cfgDockerHint")}>
                  {showContainers && dockerUp !== null && (
                    <SettingStatus tone={dockerUp ? "green" : "faint"}>
                      {dockerUp ? t("dockerRunning") : t("dockerNotFound")}
                    </SettingStatus>
                  )}
                  <Switch
                    checked={showContainers}
                    onCheckedChange={onShowContainersChange}
                    aria-label={t("cfgDocker")}
                  />
                </SettingLine>
              </SettingGroup>
              <SshSection remote={remote} />
              <TailnetSection />
              <SettingGroup title={t("settingsEditor")}>
                <SettingLine label={t("cfgEditor")} hint={editorPath ?? t("cfgEditorHint")}>
                  <Select
                    value={editor}
                    onChange={onEditorChange}
                    className={SETTING_FIELD}
                    options={[
                      { value: "", label: t("defaultEditorSystem") },
                      ...editors.map((e) => ({ value: e.id, label: e.name })),
                    ]}
                  />
                </SettingLine>
                <SettingLine label={t("cfgFileLinks", { combo: IS_MAC ? "⌘" : "Ctrl" })} hint={t("cfgFileLinksHint")}>
                  <Switch
                    checked={filesInTyba}
                    aria-label={t("cfgFileLinks", { combo: IS_MAC ? "⌘" : "Ctrl" })}
                    onCheckedChange={(c) => {
                      setFilesInTyba(c);
                      setFileLinksEnabled(c);
                    }}
                  />
                </SettingLine>
              </SettingGroup>
            </>
          )}

          {!searching && section === "cli" && <CliSection />}

          {!searching && section === "security" && <SecuritySection />}

          {!searching && section === "shortcuts" &&
            actionsByCategory().map(([category, actions], i) =>
              actions.length === 0 ? null : (
                <SettingGroup
                  key={category}
                  title={t(KEY_CATEGORY_LABEL_KEYS[category])}
                  note={
                    i === 0 ? (
                      <button
                        type="button"
                        onClick={() => onBindingsChange({ ...DEFAULT_BINDINGS })}
                        className="font-semibold text-tyba-blue hover:underline"
                      >
                        {t("shortcutsRestore")}
                      </button>
                    ) : undefined
                  }
                >
                  {actions.map((action) => (
                    <ShortcutRow
                      key={action}
                      action={action}
                      combo={bindings[action]}
                      onRebind={(combo) => onBindingsChange({ ...bindings, [action]: combo })}
                    />
                  ))}
                </SettingGroup>
              ),
            )}

          {!searching && section === "about" && <AboutSection version={version} update={update} />}

          {configPath && (
            <div className="mt-10 text-[13px] text-tyba-text-muted">
              <Trans
                i18nKey="cfgFileFoot"
                values={{ path: homeShort(configPath) }}
                components={{ file: <span className="font-mono text-[12.5px] text-tyba-text" /> }}
              />
              <button
                type="button"
                onClick={onOpenConfig}
                className="ml-1 font-semibold text-tyba-blue hover:underline"
              >
                {t("cfgFileOpen")}
              </button>
            </div>
          )}
        </div>
      </div>
      <SettingsRail
        section={section}
        onSection={(s) => {
          setQuery("");
          setSection(s);
          contentRef.current?.scrollTo({ top: 0 });
        }}
        collapsed={railCollapsed}
        onToggle={toggleRail}
        onClose={onClose}
        search={search}
      />
    </div>
  );
}
