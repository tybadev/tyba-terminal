import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  CaretDown,
  CornersOut,
  Desktop,
  Eject,
  GitPullRequest,
  HardDrive,
  Laptop,
  Plus,
  Users,
  X,
} from "@phosphor-icons/react";

import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "./ui/dropdown-menu";

import { DockerIcon } from "./icons/DockerIcon";
import { GitIcon } from "./icons/GitIcon";
import { ShellGlyph } from "./icons/ShellGlyph";
import { agentGlyph } from "./icons/agentGlyph";

import i18n from "../i18n";
import { formatCombo, tabDigitCombo } from "@/lib/keys";
import {
  leafSessions,
  paneSession,
  type ProfileMode,
  type Session,
  type SessionCwd,
  type SessionId,
  type PaneId,
  type Tab,
  type TabId,
} from "../lib/ipc";
import { zoomCapsule } from "../lib/panes";
import { loginAccountKey } from "../lib/accountProfileView";
import type { ProfileRef } from "../lib/accountProfile";
import {
  choiceMode,
  sessionProfileView,
  tabProfileMenuSession,
  tabProfileSession,
  type SessionProfileView,
} from "../lib/profileMode";
import { ProfileDot } from "./ProfileChip";
import { ProfileMenu } from "./ProfileMenu";
import { tabAttention } from "../lib/sessionStatus";
import { remoteTabGlyph } from "../lib/remoteTab";
import { isTailnetHost } from "../lib/tailnet";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "./ui/context-menu";
import { splitTabs } from "../lib/tabOverflow";
import {
  baseName,
  containerName,
  isEditorDirty,
  langGlyph,
  parseContentView,
  useContentTabsVersion,
} from "../lib/contentTabs";
import { compactPath, dirLabel } from "../lib/workspaceCwd";
import {
  filete,
  rodaParaHorizontal,
  temAntes,
  temDepois,
  trazerParaVista,
} from "../lib/tabScroll";

interface Props {
  tabs: Tab[];
  activeTab: TabId | null;
  sessions: Session[];
  cwds: Record<string, SessionCwd>;
  onActivate: (id: TabId) => void;
  onClose: (id: TabId) => void;
  onNew: () => void;
  /** Cor de cada Host (`Host.color`), para o glifo da aba de sessão no daemon dele. */
  hostColors?: Record<string, string | null>;
  /** "Desanexar" no menu da aba de sessão no daemon de um host (decisão 5 do R2). */
  onDetach?: (sessionId: SessionId) => void;
  /** Clique na cápsula "⤢ 1 de N" da aba maximizada (quadro PanesZoomTroca Z2). */
  onRestoreZoom?: (pane: PaneId) => void;
  /** O atalho de maximizar, para o tooltip da cápsula. */
  zoomCombo?: string;
  /** O agente que roda numa sessão (`claude`, `codex`…), para o glifo do pane. */
  agentOf?: (session: SessionId) => string | null;
  /** Sessões deste lado com um aparelho do tailnet nelas agora (T4g). */
  visited?: ReadonlySet<SessionId>;
  /** Depois do "+": a pílula "X aqui" (T4g). */
  trailing?: React.ReactNode;
  /** Perfil na sessão: os perfis do menu do ponto e do menu de contexto
   * (nulo até chegar; vazio, sem menu). */
  profiles?: readonly ProfileRef[] | null;
  /** A escolha no menu do perfil, para a sessão que o ponto representa. */
  onPickProfile?: (session: SessionId, mode: ProfileMode) => void;
  /** "Gerenciar perfis…": Configurações › Perfis. */
  onManageProfiles?: () => void;
}

/** A sessão no daemon de um host (R2) que a aba mostra, se for o caso. */
function hostDaemonSession(tab: Tab, sessions: Map<SessionId, Session>): Session | null {
  if (!tab.root || tab.view) return null;
  for (const sid of leafSessions(tab.root)) {
    const session = sessions.get(sid);
    if (session?.kind.type === "remote") return session;
  }
  return null;
}

/** Sessão de container (shell `docker exec`) que a aba mostra, se for o caso. */
function containerSession(tab: Tab, sessions: Map<SessionId, Session>): Session | null {
  if (!tab.root) return null;
  for (const sid of leafSessions(tab.root)) {
    const session = sessions.get(sid);
    if (session?.kind.type === "container") return session;
  }
  return null;
}

// Selo de linguagem no editor, docker azul no container, git no
// diff/histórico e, na aba de terminal, o glifo da barra lateral. As demais
// abas (vistas como Conexões) são só texto — `null` aqui.
export function tabIcon(
  tab: Tab,
  sessions: Map<SessionId, Session>,
  hostColors: Record<string, string | null>,
  agentOf?: (session: SessionId) => string | null,
  visited?: ReadonlySet<SessionId>,
): React.ReactNode {
  // Um aparelho do tailnet está numa sessão desta aba (quadro T4g): o laptop
  // azul enquanto ele estiver ali.
  if (visited && visited.size > 0 && tab.root && leafSessions(tab.root).some((s) => visited.has(s))) {
    return <Laptop size={13} className="text-tyba-blue" />;
  }
  // Sessão no daemon de um host (escolhas 1 e 2 do RemotoR2): o glifo de
  // servidor na cor do Host ao vivo, apagado fora do ar.
  const glyph = remoteTabGlyph(hostDaemonSession(tab, sessions));
  // Aparelho do tailnet (quadro T4, escolha 16): o computador azul, apagado
  // sem conexão; o SSH segue com o servidor na cor do Host.
  if (glyph && isTailnetHost(glyph.hostId)) {
    return <Desktop size={13} className={glyph.live ? "text-tyba-blue" : "text-tyba-text-faint"} />;
  }
  if (glyph) {
    const color = hostColors[glyph.hostId];
    return (
      <HardDrive
        size={13}
        className={glyph.live ? undefined : "text-tyba-text-faint"}
        style={glyph.live && color ? { color: `var(--tyba-${color})` } : undefined}
      />
    );
  }
  const content = parseContentView(tab.view);
  if (content?.kind === "editor") {
    const glyph = langGlyph(content.rel);
    return (
      <span className={`font-mono text-[10px] font-medium ${glyph.className}`}>
        {glyph.text}
      </span>
    );
  }
  if (content?.kind === "container-logs" || containerSession(tab, sessions)) {
    return <DockerIcon size={13} className="text-tyba-blue" />;
  }
  if (content?.kind === "session-diff") return <GitIcon size={12} />;
  if (content?.kind === "git-log") return <GitIcon size={12} className="text-tyba-blue" />;
  if (content?.kind === "pr-list" || content?.kind === "pr") {
    return <GitPullRequest size={12} className="text-tyba-blue" />;
  }
  // Aba de terminal (dono, 2026-12-11): um glifo por pane, o da barra
  // lateral — o do agente que roda nele ou o de shell. Aba dividida empilha
  // os glifos um à frente do outro, o do pane em foco na frente; trocar o
  // foco reordena. O ponto de atenção pousa no canto do grupo.
  if (tab.root && !tab.view) {
    const glyphs = paneGlyphs(tab.root, agentOf, tab.active_pane);
    if (glyphs.length === 1) return glyphs[0];
    return (
      <span className="flex items-center -space-x-1.5">
        {glyphs.map((glyph, i) => (
          <span
            key={i}
            className="relative grid size-[15px] place-items-center rounded-full bg-[var(--tyba-paper-solid)]"
            style={{ zIndex: glyphs.length - i }}
          >
            {glyph}
          </span>
        ))}
      </span>
    );
  }
  return null;
}

/** Até três panes: dividir mais que isso não cabe numa aba de 160px. */
const MAX_GLYPHS = 3;

/** Os glifos dos panes, o do pane em foco primeiro. */
function paneGlyphs(
  root: NonNullable<Tab["root"]>,
  agentOf?: (session: SessionId) => string | null,
  activePane?: Tab["active_pane"],
): React.ReactNode[] {
  const sessions = leafSessions(root);
  const focused = activePane ? paneSession(root, activePane) : null;
  const ordered = focused ? [focused, ...sessions.filter((sid) => sid !== focused)] : sessions;
  return ordered
    .slice(0, MAX_GLYPHS)
    .map((sid) => {
      const agent = agentOf?.(sid) ?? null;
      return (
        <span key={sid} className="flex">
          {agent ? agentGlyph(agent, 13) : <ShellGlyph size={13} />}
        </span>
      );
    });
}

/** Perfis (P4): a sessão que o ponto da aba de terminal representa, a do
 *  pane em foco primeiro. */
function tabPanes(tab: Tab): SessionId[] {
  if (!tab.root || tab.view) return [];
  const leaves = leafSessions(tab.root);
  const focused = tab.active_pane ? paneSession(tab.root, tab.active_pane) : null;
  return focused ? [focused, ...leaves.filter((id) => id !== focused)] : leaves;
}

function tabProfile(tab: Tab, sessions: Map<SessionId, Session>) {
  return tabProfileSession(tabPanes(tab), sessions);
}

/** O ponto da aba (PerfilNaSessao, prancha 8): cheio em Automático, anel em
 *  volta de um ponto menor quando fixado, anel cinza com o perfil removido.
 *  Sem perfil (ou Padrão fixado), nada. */
function TabProfileDot({ view }: { view: SessionProfileView | null }) {
  if (!view) return null;
  if (view.kind === "gone") return <ProfileDot name={i18n.t("profileRemovedUsingDefault")} color={null} ring />;
  if (view.kind === "default" || !view.profile) return null;
  return <ProfileDot name={view.profile.name} color={view.profile.color} ring={view.kind === "pinned"} />;
}

/** O cwd da primeira sessão da aba que já tem um — o rótulo usa a pasta, o
 *  tooltip o caminho inteiro. */
function tabCwd(tab: Tab, cwds: Record<string, SessionCwd>): string | null {
  if (!tab.root || tab.view) return null;
  for (const sid of leafSessions(tab.root)) {
    const cwd = cwds[sid]?.cwd;
    if (cwd) return cwd;
  }
  return null;
}

export function tabLabel(
  tab: Tab,
  sessions: Map<SessionId, Session>,
  cwds: Record<string, SessionCwd>,
): string {
  const content = parseContentView(tab.view);
  if (content?.kind === "editor") return baseName(content.rel);
  if (content?.kind === "container-logs") {
    return i18n.t("tabContainerLogs", { name: containerName(content.containerId) });
  }
  if (content?.kind === "git-log") return i18n.t("tabGitHistory");
  if (content?.kind === "pr-list") return i18n.t("tabPrList");
  if (content?.kind === "pr") return i18n.t("tabPr", { number: content.number });
  if (content?.kind === "session-diff") {
    const cwd = cwds[content.session]?.cwd;
    return cwd ? `${i18n.t("tabSessionDiff")} · ${compactPath(cwd)}` : i18n.t("tabSessionDiff");
  }
  if (tab.view) return i18n.t(tab.view);
  // Título dado à aba (`tyba rename -t`, config de lançamento): vence a
  // pasta e o pane, senão o nome nunca aparece numa aba de shell.
  if (tab.title) return tab.title;
  const container = containerSession(tab, sessions);
  if (container?.kind.type === "container") {
    const id = container.kind.container_id;
    const known = containerName(id);
    const name = known !== id.slice(0, 12) ? known : container.title.replace(/^sh: /, "");
    return i18n.t("tabContainerShell", { name });
  }
  // Perfis (P3): a aba de login diz a conta, não a pasta.
  const login = tab.root
    ? leafSessions(tab.root)
        .map((id) => sessions.get(id)?.login_for)
        .find(Boolean)
    : null;
  if (login) return i18n.t("profileLoginTab", { account: i18n.t(loginAccountKey(login)) });
  const cwd = tabCwd(tab, cwds);
  if (cwd) return dirLabel(cwd);
  if (!tab.root) return "shell";
  const bound = leafSessions(tab.root)
    .map((id) => sessions.get(id)?.title)
    .filter(Boolean);
  return bound[0] ?? "shell";
}

export function TabBar({
  tabs,
  activeTab,
  sessions,
  cwds,
  onActivate,
  onClose,
  onNew,
  hostColors = {},
  onDetach,
  onRestoreZoom,
  zoomCombo,
  agentOf,
  visited,
  trailing,
  profiles = null,
  onPickProfile,
  onManageProfiles,
}: Props) {
  const { t } = useTranslation();
  const byId = new Map(sessions.map((s) => [s.id, s]));
  // Rótulo (nome do container) e ponto de não salvo vêm do estado efêmero.
  useContentTabsVersion();

  const faixaRef = useRef<HTMLDivElement>(null);
  const ativaRef = useRef<HTMLDivElement>(null);
  const apagarRef = useRef<number | undefined>(undefined);
  const [borda, setBorda] = useState({ antes: false, depois: false });
  const [marca, setMarca] = useState({ esquerda: 0, largura: 100 });
  // Knob do segmentado: o cartão branco desliza até a aba ativa, com a mesma
  // mola do SegmentedControl, em vez de a placa trocar de aba de uma vez.
  const [knob, setKnob] = useState<{ x: number; w: number } | null>(null);
  useLayoutEffect(() => {
    const el = ativaRef.current;
    const next = el ? { x: el.offsetLeft, w: el.offsetWidth } : null;
    setKnob((prev) => (prev?.x === next?.x && prev?.w === next?.w ? prev : next));
  });
  const [rolando, setRolando] = useState(false);

  const medir = useCallback(() => {
    const el = faixaRef.current;
    if (!el) return;
    // A largura do conteúdo vem da última aba, não do `scrollWidth`: o knob
    // é absoluto e a mola dele passa da borda na animação — o navegador conta
    // isso como transbordo, e o fade da direita acendia com tudo cabendo.
    const ultima = el.lastElementChild as HTMLElement | null;
    const fim = ultima ? ultima.offsetLeft + ultima.offsetWidth + 3 : el.clientWidth;
    const faixa = { scrollLeft: el.scrollLeft, clientWidth: el.clientWidth, scrollWidth: fim };
    const antes = temAntes(faixa);
    const depois = temDepois(faixa);
    setBorda((prev) => (prev.antes === antes && prev.depois === depois ? prev : { antes, depois }));
    const next = filete(faixa);
    setMarca((prev) =>
      prev.esquerda === next.esquerda && prev.largura === next.largura ? prev : next,
    );
  }, []);
  // O conteúdo muda sem a faixa mudar de tamanho nem rolar — o rótulo chega
  // depois, um pane fecha e a aba perde um glifo. Medir a cada render é barato
  // (três leituras de layout) e o estado só muda quando a borda muda.
  useLayoutEffect(medir);

  // O filete acende ao rolar e apaga sozinho. O mesmo filamento significa
  // "vivo" no topo da aba; deixá-lo aceso embaixo o tempo todo daria duas
  // leituras para a mesma luz.
  // Fechar aba (⌘W) rola a faixa sem ninguém rolar: o conteúdo encolhe e o
  // navegador puxa o scroll, e a faixa traz a nova ativa para a vista. O
  // filete aceso ali é uma barra que aparece do nada; nesse intervalo, só mede.
  const quietoAteRef = useRef(0);
  const contagemRef = useRef(tabs.length);
  useLayoutEffect(() => {
    if (tabs.length < contagemRef.current) quietoAteRef.current = performance.now() + 600;
    contagemRef.current = tabs.length;
  }, [tabs.length]);

  const aoRolar = useCallback(() => {
    medir();
    if (performance.now() < quietoAteRef.current) return;
    setRolando(true);
    window.clearTimeout(apagarRef.current);
    apagarRef.current = window.setTimeout(() => setRolando(false), 700);
  }, [medir]);

  // A faixa muda de tamanho sem ninguém rolar: abrir a sidebar, dividir o
  // painel, redimensionar a janela. Sem observar isso, o fade fica aceso
  // apontando para abas que passaram a caber.
  useEffect(() => {
    const el = faixaRef.current;
    if (!el) return;
    medir();
    const observador = new ResizeObserver(medir);
    observador.observe(el);
    return () => observador.disconnect();
  }, [medir, tabs.length]);

  useEffect(() => () => window.clearTimeout(apagarRef.current), []);

  // Trocar de aba por atalho (⌘1…⌘9) podia ativar uma aba fora da vista: o
  // conteúdo mudava e a faixa não dava sinal de onde ele foi parar.
  useEffect(() => {
    const el = faixaRef.current;
    const alvo = ativaRef.current;
    if (!el || !alvo) return;
    const destino = trazerParaVista(el, {
      esquerda: alvo.offsetLeft,
      largura: alvo.offsetWidth,
    });
    if (destino === null) return;
    el.scrollTo({ left: destino, behavior: "smooth" });
  }, [activeTab, tabs.length]);

  const { shown, hidden } = splitTabs(tabs, (tab) => tab.id === activeTab, 5);
  const attentionOf = (tab: Tab) =>
    tab.root ? tabAttention(leafSessions(tab.root).map((sid) => byId.get(sid))) : null;
  const hiddenAttention = hidden.some((tab) => attentionOf(tab));

  return (
    // Opção G: as abas moram na migalha da barra, num degrau de tinta; a
    // ativa é a placa. Passou de 6, o resto vai para a lista do `+N`.
    <div className="flex min-w-0 items-center">
      <div className="relative flex min-w-0">
      <div
        ref={faixaRef}
        onScroll={aoRolar}
        onWheel={(e) => {
          const passo = rodaParaHorizontal(e.nativeEvent);
          if (passo === 0 || !faixaRef.current) return;
          faixaRef.current.scrollLeft += passo;
        }}
        // Mesmo desenho do segmentado do Docker (dono, 2026-11-20): trilho em
        // pílula e a aba ativa no knob branco.
        className={`tyba-sem-barra relative flex h-[34px] min-w-0 items-stretch overflow-x-auto rounded-full bg-tyba-text/[.06] p-[3px] ${
          borda.antes ? "tyba-fade-x--ini" : ""
        } ${borda.depois ? "tyba-fade-x--fim" : ""}`}
      >
      {knob && (
        <span
          aria-hidden
          className="tyba-pill-on pointer-events-none absolute top-[3px] bottom-[3px] left-0 rounded-full transition-[transform,width] duration-300 ease-[cubic-bezier(.3,1.4,.5,1)] motion-reduce:transition-none"
          style={{ width: knob.w, transform: `translateX(${knob.x}px)` }}
        />
      )}
      {shown.map((tab) => {
        const i = tabs.indexOf(tab);
        const isActive = tab.id === activeTab;
        // Selo de "parou por sua causa" — decidido em `tabAttention` (testado);
        // aqui só se pinta, no mesmo desenho do ponto da barra lateral.
        const attention = attentionOf(tab);
        const icon = tabIcon(tab, byId, hostColors, agentOf, visited);
        const profileOf = tabProfile(tab, byId);
        const profileView = profileOf ? sessionProfileView(profileOf.session, profiles) : null;
        // O menu troca o perfil do pane em foco, e só se for shell local.
        const menuOf = tabProfileMenuSession(tabPanes(tab), byId);
        const menuView = menuOf ? sessionProfileView(menuOf.session, profiles) : null;
        // Sem perfil criado, nada de menu: o perfil não vira atrito.
        const profileMenu =
          menuOf && menuView && onPickProfile && profiles && profiles.length > 0
            ? (parts: Parameters<typeof ProfileMenu>[0]["parts"]) => (
                <ProfileMenu
                  parts={parts}
                  view={menuView}
                  profiles={profiles}
                  onPick={(choice) => onPickProfile(menuOf.id, choiceMode(choice))}
                  onManage={onManageProfiles}
                />
              )
            : null;
        const showsProfile = Boolean(
          profileView && (profileView.kind === "gone" || ((profileView.kind === "auto" || profileView.kind === "pinned") && profileView.profile)),
        );
        // Decisão do dono (2026-12-16) acima do quadro: com perfil criado, a
        // aba de shell local sem perfil mostra o ponto vazio, para achar onde
        // se troca; ele abre o mesmo menu.
        const dot = showsProfile ? (
          <TabProfileDot view={profileView} />
        ) : (
          <ProfileDot name={t("profileNone")} color={null} hollow />
        );
        const hasDot = showsProfile || Boolean(profileMenu);
        const onHost = onDetach ? hostDaemonSession(tab, byId) : null;
        const button = (
          <button
            onClick={() => onActivate(tab.id)}
            title={(() => {
              const combo = formatCombo(tabDigitCombo(i + 1));
              const cwd = tabCwd(tab, cwds);
              return cwd ? `${compactPath(cwd)} · ${combo}` : combo;
            })()}
            // Quadro Header (`.tab`): 28 de altura, 14 de lado, 12.5/500; a
            // ativa em 600. O X de fechar flutua no respiro da direita, sem
            // alargar a aba.
            className={`group relative flex min-w-0 flex-1 items-center gap-1.5 rounded-full text-[12.5px] transition-colors duration-200 ${
              hasDot ? "pr-3.5 pl-1.5" : "px-3.5"
            } ${
              isActive
                ? "font-semibold text-tyba-text"
                : "font-medium text-tyba-text-muted hover:text-tyba-text"
            }`}
          >
            {icon ? (
              <span
                className={`relative flex shrink-0 ${
                  isActive ? "text-tyba-text" : "text-tyba-text-muted"
                }`}
              >
                {icon}
                {attention && (
                  <span
                    aria-hidden
                    title={t(attention.labelKey)}
                    className={`absolute -right-0.5 -top-0.5 size-1.5 rounded-full ${attention.dotClass}`}
                  />
                )}
              </span>
            ) : (
              // Aba só texto: o selo de atenção, sem ícone onde pousar, vira
              // um ponto antes do nome.
              attention && (
                <span
                  aria-hidden
                  title={t(attention.labelKey)}
                  className={`size-1.5 shrink-0 rounded-full ${attention.dotClass}`}
                />
              )
            )}
            {attention && (
              <span className="sr-only">{t(attention.labelKey)}</span>
            )}
            <span className="min-w-0 flex-1 truncate text-left">
              {tabLabel(tab, byId, cwds)}
            </span>
            {(() => {
              const capsule = zoomCapsule(tab.root, tab.zoomed);
              const zoomed = tab.zoomed;
              if (!capsule || !zoomed) return null;
              return (
                <span
                  role="button"
                  title={zoomCombo ? t("paneZoomRestore", { combo: zoomCombo }) : undefined}
                  onClick={(e) => {
                    e.stopPropagation();
                    onRestoreZoom?.(zoomed);
                  }}
                  className="flex h-[18px] shrink-0 items-center gap-1 rounded-full px-1.5 text-[10.5px] font-medium text-[var(--tyba-primary)] [box-shadow:inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-primary)_45%,transparent)] group-hover:mr-2.5"
                >
                  <CornersOut size={10} />
                  {t("paneZoomCapsule", capsule)}
                </span>
              );
            })()}
            {isEditorDirty(tab.view) && (
              <span
                role="img"
                aria-label={t("filesDirty")}
                title={t("filesDirty")}
                className="size-[7px] shrink-0 rounded-full bg-tyba-text group-hover:hidden"
              />
            )}
            <span
              role="button"
              aria-label={t("closeTab")}
              onClick={(e) => {
                e.stopPropagation();
                onClose(tab.id);
              }}
              className="absolute right-[3px] top-1/2 -translate-y-1/2 rounded-[3px] text-tyba-text-faint opacity-0 transition-opacity hover:text-tyba-text group-hover:opacity-100"
            >
              <X size={11} weight="bold" />
            </span>
          </button>
        );
        // O ponto fica fora do botão da aba (não há botão dentro de botão):
        // só ele abre o perfil da sessão; o resto da aba ativa como sempre.
        const pill = (
          <div
            key={tab.id}
            ref={isActive ? ativaRef : undefined}
            className="relative z-[1] flex max-w-40 shrink-0 items-stretch"
          >
            {hasDot &&
              (profileMenu ? (
                <DropdownMenu>
                  <DropdownMenuTrigger
                    aria-label={t("profileSession")}
                    className="flex shrink-0 items-center rounded-l-full pl-3.5 outline-none"
                  >
                    {dot}
                  </DropdownMenuTrigger>
                  <DropdownMenuContent align="start" className="w-[272px]">
                    {profileMenu({ Item: DropdownMenuItem, Separator: DropdownMenuSeparator })}
                  </DropdownMenuContent>
                </DropdownMenu>
              ) : (
                <span className="flex shrink-0 items-center pl-3.5">{dot}</span>
              ))}
            {button}
          </div>
        );
        const detach = onHost && onDetach ? onHost : null;
        if (!detach && !profileMenu) return pill;
        return (
          <ContextMenu key={tab.id}>
            <ContextMenuTrigger asChild>{pill}</ContextMenuTrigger>
            <ContextMenuContent className="min-w-[210px]">
              {detach && onDetach && (
                <ContextMenuItem onSelect={() => onDetach(detach.id)}>
                  <Eject size={15} />
                  {t("remoteDetach")}
                </ContextMenuItem>
              )}
              {profileMenu && (
                <ContextMenuSub>
                  <ContextMenuSubTrigger>
                    <Users size={15} />
                    {t("profileSession")}
                  </ContextMenuSubTrigger>
                  <ContextMenuSubContent className="w-[272px]">
                    {profileMenu({ Item: ContextMenuItem, Separator: ContextMenuSeparator })}
                  </ContextMenuSubContent>
                </ContextMenuSub>
              )}
            </ContextMenuContent>
          </ContextMenu>
        );
      })}
      {hidden.length > 0 && (
        <DropdownMenu>
          <DropdownMenuTrigger
            aria-label={t("moreTabs", { count: hidden.length })}
            className="flex shrink-0 items-center gap-1.5 rounded-full px-3.5 text-[12.5px] font-medium text-tyba-text-muted hover:text-tyba-text"
          >
            {hiddenAttention && (
              <span aria-hidden className="size-1.5 rounded-full bg-tyba-amber" />
            )}
            {/* Os glifos das escondidas, empilhados (dono, 2026-12-11). */}
            <span aria-hidden className="flex items-center text-tyba-text-muted">
              {hidden.slice(0, MAX_GLYPHS).map((tab) => {
                const icon = tab.root && !tab.view
                  ? paneGlyphs(tab.root, agentOf, tab.active_pane)[0]
                  : tabIcon(tab, byId, hostColors, agentOf, visited);
                return icon ? (
                  <span key={tab.id} className="flex">
                    {icon}
                  </span>
                ) : null;
              })}
            </span>
            +{hidden.length}
            <CaretDown size={13} />
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="w-64">
            <DropdownMenuLabel className="text-[11px] tracking-[0.08em] text-tyba-text-faint">
              {t("moreTabs", { count: hidden.length })}
            </DropdownMenuLabel>
            {hidden.map((tab) => {
              const attention = attentionOf(tab);
              const cwd = tabCwd(tab, cwds);
              const icon = tabIcon(tab, byId, hostColors, agentOf, visited);
              return (
                <DropdownMenuItem
                  key={tab.id}
                  onSelect={() => onActivate(tab.id)}
                  className="gap-2.5 text-[13px]"
                >
                  {icon ? (
                    <span aria-hidden className="relative flex shrink-0 text-tyba-text-muted">
                      {icon}
                      {attention && (
                        <span
                          className={`absolute -right-0.5 -top-0.5 size-1.5 rounded-full ${attention.dotClass}`}
                        />
                      )}
                    </span>
                  ) : (
                    <span
                      aria-hidden
                      className={`size-1.5 shrink-0 rounded-full ${
                        attention ? attention.dotClass : "bg-tyba-text-faint"
                      }`}
                    />
                  )}
                  {attention && <span className="sr-only">{t(attention.labelKey)}</span>}
                  <span className="min-w-0 flex-1 truncate">{tabLabel(tab, byId, cwds)}</span>
                  {cwd && (
                    <span className="max-w-24 truncate text-[11px] text-tyba-text-faint">
                      {compactPath(cwd)}
                    </span>
                  )}
                </DropdownMenuItem>
              );
            })}
          </DropdownMenuContent>
        </DropdownMenu>
      )}
      </div>
      {/* Fora da faixa que rola: dentro dele o filete rolaria junto e a
          posição deixaria de significar posição. E fora da máscara, senão o
          fade das bordas o apagaria justamente nas pontas, que é onde ele
          precisa ser lido. */}
      {(borda.antes || borda.depois) && (
        <div
          aria-hidden
          className={`tyba-filete ${rolando ? "tyba-filete--vivo" : ""}`}
          style={{ left: `${marca.esquerda}%`, width: `${marca.largura}%` }}
        />
      )}
      </div>
      {/* Nova aba: botão fantasma fora do degrau, como no quadro. No claro
          é o Button ghost sm só de ícone do Muriki: 34×34, raio 10, a 10px
          das abas (`--tyba-mk-ib*`). */}
      <button
        onClick={onNew}
        aria-label={t("newTab")}
        className="ml-[var(--tyba-mk-hd-gap,6px)] flex size-[var(--tyba-mk-ib,32px)] shrink-0 items-center justify-center rounded-[var(--tyba-mk-ib-r,8px)] text-tyba-text-muted transition-colors hover:bg-tyba-text/[.05] hover:text-tyba-text"
      >
        <Plus size={16} />
      </button>
      {trailing}
    </div>
  );
}
