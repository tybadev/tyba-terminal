import { useEffect, useRef, useState } from "react";
import { TERMINAL_FONT_EVENT, getTerminalFont, terminalFontFamily } from "@/lib/terminalFont";
import {
  ArrowsLeftRight,
  CaretDoubleRight,
  CornersIn,
  CornersOut,
  Plus,
  Terminal as TerminalGlyph,
} from "@phosphor-icons/react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon } from "@xterm/addon-search";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import { WebglAddon } from "@xterm/addon-webgl";
import "@xterm/xterm/css/xterm.css";

import i18n from "../i18n";
import { CanoStatus } from "./CanoStatus";
import { SessionNoticeBar } from "./SessionNoticeBar";
import { AgentAccountNotice } from "./AgentAccountNotice";
import { markGesture } from "../lib/gesturePerf";
import type { ProfileColor } from "../lib/accountProfile";
import { ApprovalPanel } from "./ApprovalPanel";
import type { AgentRunner, ApprovalRequest, RemoteInstall } from "../lib/ipc";

import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuShortcut,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import {
  openExternalUrl,
  readClipboardPaste,
  writeClipboardText,
} from "../lib/clipboard";
import {
  onPtyExit,
  onPtyOutput,
  resizeSession,
  attachSession,
  detachSession,
  writeToSession,
  getPref,
  terminalOpenPathExternal,
  type SessionId,
  type CanoFailure,
  type ConnectionState,
  type AuthAlertKind,
  type SessionTransport,
} from "../lib/ipc";
import {
  authAlertMessageKey,
  exitedSessionNotice,
} from "../lib/authAlert";
import { exitedBar } from "../lib/previousVersion";
import {
  COLOR_QUERY_OSC,
  QUERY_SEQUENCES,
  silenceOscReply,
  silenceReply,
  type PaneNotice,
} from "../lib/remoteSession";
import {
  nativePasteSuppressed,
  registerTerm,
  unregisterTerm,
} from "../lib/termRegistry";
import {
  cellAtPoint,
  createTerminalLinkProvider,
  hasOpenModifier,
  linksAtBufferLine,
  opensLinkOnMouseDown,
  parsePathUri,
  rangeContains,
} from "../lib/terminalLinks";
import { EDITOR_PREF_KEY, fileLinksEnabled } from "../lib/fileLinks";
import { openTerminalPath } from "../lib/terminalPathOpen";
import { pushToast, toastError } from "../lib/toast";
import { openEditorTab } from "../lib/contentTabs";
import { IS_MAC } from "../lib/platform";
import {
  hiddenFraction,
  nonEmptyLine,
  sameRect,
  usedRowsFromLastLine,
} from "../lib/liveSeam";
import {
  DEFAULT_BINDINGS,
  keydownGoesToPty,
  ptyEnterFor,
  type Bindings,
} from "../lib/keys";
import { getTerminalTheme, onTerminalThemeChange } from "../theme";
import { MIN_CONTRAST, transparentOf } from "../lib/contrast";
import { ColorQueryTerminators, colorQueryReply } from "../lib/colorQueryReply";
import { nodeFontSize, nodeGrid, nodeLiveClip, nodeZoomStyle, type Cell } from "../lib/nodeTerminal";

export const RELAYOUT_EVENT = "tyba:relayout";

/**
 * Padding vertical da caixa do terminal, em px.
 *
 * Mora aqui, e não nas classes, porque o recorte da faixa ao vivo precisa
 * descontar exatamente este valor: as linhas ocupam a caixa MENOS ele, e
 * recortar pela altura cheia parte a última linha ao meio. Duas fontes de
 * verdade para o mesmo número foi como esse bug nasceu.
 */
/**
 * Recuo lateral do bloco em execução, em px.
 *
 * Sem ele o bloco ativo vai de ponta a ponta do painel enquanto os cartões
 * parados respeitam a margem da lista — o em execução fica encostado nas
 * bordas e destoa de todos os outros.
 *
 Encolhe a CAIXA, e o fundo do painel aparece atrás — é ele que dá a margem,
 * do mesmo jeito que a lista dá a dos cartões. Virar padding em vez de margem
 * faria o terminal pintar até a borda do painel e a área fora da moldura
 * mostraria a cor dele, como se o bloco não terminasse ali.
 *
 * Entra na largura, então mexe no número de colunas. É um ajuste de LAYOUT,
 * constante durante a sessão: a regra que não pode cair é o PTY não ser
 * redimensionado POR COMANDO, e essa continua de pé.
 */
export const LIVE_INSET_X_PX = 8;
export const LIVE_PAD_TOP_PX = 8;
export const LIVE_PAD_BOTTOM_PX = 12;
export const LIVE_PAD_Y_PX = LIVE_PAD_TOP_PX + LIVE_PAD_BOTTOM_PX;
export const FONT_SIZE_EVENT = "tyba:font-size";

const EXIT_BANNER_SETTLE_MS = 120;

const IS_WINDOWS = navigator.platform.toUpperCase().includes("WIN");

// O ConPTY passou a emitir as sequências de wrap corretas no build 21376 do
// Win11 (microsoft/terminal#405). Informar `backend`+`buildNumber` ao xterm
// desliga o reflow duplo que embaralha o terminal no resize: em vez de recalcular
// a quebra de linha por conta própria (heurística "última coluna não-branca"), o
// xterm passa a confiar nos marcadores do ConPTY — que no core roda com
// PSEUDOCONSOLE_RESIZE_QUIRK. Como a jaula ConPTY é alvo exclusivo do Win11, o
// piso 21376 é sempre satisfeito.
const WINDOWS_PTY: { backend: "conpty"; buildNumber: number } = {
  backend: "conpty",
  buildNumber: 21376,
};

export function requestTerminalRelayout() {
  requestAnimationFrame(() => window.dispatchEvent(new Event(RELAYOUT_EVENT)));
}

let defaultFontSize = 13;

/**
 * Entrelinha do terminal — e a dos blocos tem de ser a MESMA.
 *
 * O corpo do bloco é a mesma saída que estava no terminal um instante antes.
 * Métrica diferente faz o texto mudar de tamanho ao virar cartão, que é a
 * emenda voltando por outro caminho.
 */
let defaultLineHeight = 1;

/** A entrelinha mudou nas Configurações (Aparência › Entrelinha). */
export const LINE_HEIGHT_EVENT = "tyba:line-height";

/**
 * Muda a entrelinha do terminal (`1` a `1.6`) e ANUNCIA, como a fonte. Os
 * blocos não leem daqui: usam a altura de linha que o terminal MEDE, então
 * seguem a troca sozinhos e a emenda não volta.
 */
export function setDefaultLineHeight(value: number) {
  if (!(value >= 1 && value <= 1.6) || value === defaultLineHeight) return;
  defaultLineHeight = value;
  window.dispatchEvent(new CustomEvent(LINE_HEIGHT_EVENT, { detail: value }));
}

export function getDefaultLineHeight(): number {
  return defaultLineHeight;
}


/**
 * Largura de uma célula em fração do tamanho da fonte, só como ponto de partida.
 *
 * Vale enquanto o terminal daquela sessão não mediu a sua — 0,6 é o avanço da
 * JetBrains Mono, a fonte padrão. Serve para a primeira estimativa não nascer
 * sem largura nenhuma; o valor medido chega no primeiro render e manda.
 */
export const TERMINAL_CELL_WIDTH = 0.6;

/**
 * Muda o tamanho da fonte do terminal e ANUNCIA.
 *
 * O anúncio faz parte da troca: os blocos usam esta mesma métrica, e quem
 * apenas guardasse o valor deixaria o corpo dos cartões num tamanho e o
 * terminal noutro. Foi o que aconteceu com a preferência lida no boot, que
 * mudava o número sem avisar ninguém.
 */
export function setDefaultFontSize(size: number) {
  if (size < 10 || size > 20 || size === defaultFontSize) return;
  defaultFontSize = size;
  window.dispatchEvent(new CustomEvent(FONT_SIZE_EVENT, { detail: size }));
}

/**
 * O tamanho de fonte do terminal, que é preferência do dono.
 *
 * Os blocos leem daqui em vez de fixar um número: com o corpo do cartão preso
 * em 13px, aumentar a fonte do terminal fazia a saída encolher ao virar bloco.
 */
export function getDefaultFontSize(): number {
  return defaultFontSize;
}

function loadWebgl(term: Terminal, onLost: () => void): WebglAddon | null {
  try {
    const webgl = new WebglAddon();
    webgl.onContextLoss(() => {
      disposeWebgl(webgl);
      onLost();
    });
    term.loadAddon(webgl);
    return webgl;
  } catch {
    return null;
  }
}

/** O miolo do xterm que o FitAddon também lê: a célula desenhada e a barra. */
interface XtermCore {
  _renderService: { dimensions: { css: { cell: { width: number; height: number } } } };
  viewport?: { scrollBarWidth: number };
}

/** A célula (px CSS) que o renderer desenha agora — a mesma conta do FitAddon. */
function renderedCell(term: Terminal): Cell | null {
  const cell = (term as unknown as { _core: XtermCore })._core._renderService.dimensions.css.cell;
  return cell.width > 0 && cell.height > 0 ? { w: cell.width, h: cell.height } : null;
}

/** A barra de rolagem que o FitAddon desconta da largura. */
function scrollbarWidth(term: Terminal): number {
  if (term.options.scrollback === 0) return 0;
  return (term as unknown as { _core: XtermCore })._core.viewport?.scrollBarWidth ?? 0;
}

function disposeWebgl(webgl: WebglAddon | null) {
  try {
    webgl?.dispose();
  } catch {
    return;
  }
}

export interface PaneRectStyle {
  left: number;
  top: number;
  width: number;
  height: number;
}

/**
 * O bloco do menu que arruma o pane (quadro PanesZoomTroca Z1): o que
 * habilita e para onde ir vem do App, que lê o estado do core.
 */
export interface PaneMenu {
  zoomed: boolean;
  /** Pane sozinho na aba não tem o que maximizar nem com quem trocar. */
  canZoom: boolean;
  canSwap: boolean;
  /** O último pane da sessão não sai dela (o core recusa). */
  canMove: boolean;
  /** Sozinho na aba, levar para uma aba nova não muda nada. */
  canNewTab: boolean;
  zoomCombo: string;
  swapHint: string;
  /** As outras abas de terminal da sessão. */
  tabs: { id: string; label: string }[];
  onZoom: () => void;
  onSwap: () => void;
  onMoveToTab: (tab: string | null) => void;
}

interface Props {
  sessionId: SessionId;
  visible: boolean;
  focused: boolean;
  rect: PaneRectStyle | null;
  /**
   * Zoom do canvas, para o terminal de um nó do grafo. O xterm sai de baixo da
   * escala do canvas (o invólucro faz `scale(1/zoom)`) e desenha com a fonte
   * `base × zoom`: escala total 1, WebGL nítido e mouse na célula certa. As
   * colunas e linhas são as do fit em 100% (a caixa do pai, que o transform
   * não muda), e o PTY não é redimensionado por zoom. Ver `nodeTerminal`.
   */
  zoom?: number;
  /** Programa de tela cheia (nvim, hx, htop): o terminal vai de borda a borda,
   * sem a margem do bloco ao vivo — a margem virava moldura em volta do
   * editor. */
  fullBleed?: boolean;
  exited?: boolean;
  /**
   * O PTY morrer não encerra esta sessão — o core reata. Quem vive no host
   * (SSH) some da tela quando o cano cai e volta segundos depois; dizer
   * "sessão encerrada" aí é o oposto do que aconteceu, justo no instante em
   * que o dono teme ter perdido trabalho.
   */
  reattaches?: boolean;
  /**
   * Por onde a sessão fala, dito pelo core (`session://transport`).
   *
   * Num transporte de modo de controle o pane não responde a consulta nenhuma:
   * quem responde é o tmux remoto. Chega por prop porque o anúncio é do App —
   * um pane que ainda não montou perderia o evento.
   */
  transport?: SessionTransport;
  /** Fase do Cano; só SSH Session tem. */
  connection?: ConnectionState;
  connectionFailure?: CanoFailure | null;
  /** `ssh-keygen -R …` do Host, mostrado quando a digital muda. */
  knownHostsCommand?: string | null;
  onReconnect?: () => void;
  onEditHost?: () => void;
  /** Devolve true quando a rajada consumiu a tecla (não vai para este PTY). */
  onBroadcastInput?: (data: string) => boolean;
  onExit?: () => void;
  onFocus?: () => void;
  /** `insert`: na linha do TYBA entra no cursor (caminho de imagem colada). */
  onPaste?: (sessionId: SessionId, text: string, insert?: boolean) => void;
  onSearch?: () => void;
  /** `alternate` = vim/htop/less: a tela é do programa, o teclado também. */
  onAltScreen?: (alt: boolean) => void;
  /**
   * A linha do TYBA é a dona do teclado agora.
   *
   * O xterm precisa virar somente-leitura: senão são DUAS entradas para a mesma
   * linha, e o que for digitado aqui vai direto ao shell sem passar pela caixa,
   * pelo histórico nem pela confirmação de paste.
   */
  readOnly?: boolean;
  /** Clique sem seleção devolve o foco para a linha. */
  onReclaimFocus?: () => void;
  onSplit?: (kind: "v" | "h") => void;
  paneMenu?: PaneMenu | null;
  /**
   * A faixa da SSH Session: por que a sessão abriu como terminal comum (regras
   * 8, 12 e 13) ou que há um agente rodando no servidor sem jaula (regra 26).
   *
   * Uma só, já escolhida por `paneNotice` — as duas ocupariam o mesmo lugar.
   * Sem ação e sem dispensa: descreve a sessão, não pede nada.
   */
  remoteNotice?: PaneNotice | null;
  /**
   * O cartão do daemon remoto (RemotoR1, quadros 1 e 3) quando o painel não
   * está em blocos: sem lista onde entrar entre o login e o prompt, ele fica
   * no pé do painel, por cima do terminal, sem bloquear o resto do pane.
   */
  paneCard?: React.ReactNode;
  /**
   * Convite de retomar a conversa nativa do agente numa sessão que morreu com o
   * app anterior. Só o core decide se ele aparece — ver `canResumeAgentSession`.
   *
   * Só existe com `exited`: oferece religar um agente morto.
   */
  resumeNotice?: { binary: string } | null;
  onResumeAgent?: () => void;
  onDismissResume?: () => void;
  /**
   * D6: a sessão desta aba morta segue rodando num daemon de versão anterior
   * do TYBA. A faixa diz isso e o "Encerrar" mata a sessão lá; o core reabre
   * um shell novo no pane. Vence a faixa de sempre (ver `exitedBar`).
   */
  previousVersion?: boolean;
  /**
   * D7 (c): a sessão desta aba segue aberta em outro TYBA. A faixa diz isso,
   * sem ação: nada de reabrir nem retomar aqui. Vence as outras.
   */
  elsewhere?: boolean;
  /**
   * Sessão no daemon de um Host (R2): o alias dele. Os estados de conexão
   * dizem o Host (quadro 2 do RemotoR2).
   */
  remoteHost?: string | null;
  /** Decisão 3: também aberta em outro TYBA (faixa âmbar, sem ação). */
  remoteElsewhere?: boolean;
  /** Um aparelho do tailnet nesta sessão agora (quadro T4g): faixa azul fixa com "Derrubar". */
  tailnetPresence?: { message: string; onDrop: () => void } | null;
  /** Quadro 2f: a sessão de lá acabou; `code` nulo quando não se sabe. */
  remoteEnded?: { code: number | null; onReopen: () => void } | null;
  /** A faixa do guarda-corpo na aba de host (quadro SshAgenteRemoto, S1):
   * verde com o hook do servidor; âmbar quando só o pre-push vale. */
  remoteGuard?: {
    bar: "hooked" | "codex" | "partial";
    onGotIt: () => void;
    onQuiet: () => void;
  } | null;
  /** S3d: o que o agente da aba de host esperava quando a conexão caiu. */
  remoteAgentWait?: "permission" | "reply" | null;
  /** S5: a instalação do agente que o connect da aba de host faz. */
  remoteInstall?: RemoteInstall | null;
  /** S5b: "Configurações" do cartão de falha. */
  onOpenSettings?: () => void;
  /** Perfis (P3): a aba de login de uma conta do perfil. A faixa diz em que
   * perfil o login fica e volta a Configurações › Perfis. */
  profileLogin?: { name: string; onBack: () => void } | null;
  /** Perfil na sessão (PerfilNaSessao 10): shell sem integração numa pasta
   * de outro perfil. A faixa oferece reabrir nele ou dispensar. */
  /** `pinned`: a aba fixada noutro perfil; a ação volta ao Automático. */
  profileHint?: { name: string; pinned: boolean; onReopen: () => void; onDismiss: () => void } | null;
  /** O agente roda na conta de um perfil (`runsIn`; null = Padrão) e trabalha
   * na pasta de outro (`folderOf`). */
  agentAccountNotice?: {
    agent: string;
    runsIn: { name: string; color: ProfileColor } | null;
    folderOf: { name: string; color: ProfileColor };
    onDismiss: () => void;
  } | null;
  onEndPrevious?: () => void;
  /** O último "Encerrar" não matou a sessão lá: a faixa diz por quê. */
  previousError?: string | null;
  /**
   * Aba de shell que acabou sem fechar (o "Encerrar todas as sessões" a deixa
   * mostrando o fim): a faixa oferece abrir um shell novo nela.
   */
  onReopenShell?: () => void;
  /**
   * O irmão do `resumeNotice` para shell: o restart trouxe de volta um shell em
   * que rodava uma conversa do Claude, e ela ainda pode ser retomada. Quem
   * decide se aparece é o core (`shell_resume_offer`); o clique só emite a
   * intenção, e é o core que digita o `claude --resume` no shell.
   */
  shellResumeNotice?: boolean;
  onResumeShell?: () => void;
  onDismissShellResume?: () => void;
  /**
   * Entrega C -- faixa de auth de RUNTIME (F2/F8 do contrato de cobertura).
   * `null` some da tela: o dono dispensou (`onDismissAuthAlert`) ou a
   * sessão voltou a `running` (recovery), decidido em `App.tsx` -- este
   * componente só desenha o que recebe, nunca decide quando limpar.
   *
   * Preflight NÃO aparece aqui: vira toast (`authAlertToastInput`), não
   * faixa -- a sessão ainda nem tem prompt na tela nesse ponto.
   */
  authAlert?: { kind: AuthAlertKind } | null;
  onDismissAuthAlert?: () => void;
  /**
   * Pedido vermelho que o painel desta sessão mostra (o mais antigo — ver
   * `panelRequestsBySession`). Sobreposto, embaixo; `null` some. Só o App
   * decide quando some: em `approvals://resolved`, nunca por tecla.
   */
  approvalRequest?: ApprovalRequest | null;
  /**
   * Quanto da tela a saída do comando em curso ocupa, de 0 a 1.
   *
   * Recorta a faixa ao vivo na altura da saída real, para o cartão do bloco
   * nascer onde ela estava. `undefined` mostra o terminal inteiro.
   *
   * Nunca vira tamanho: entra como `top` e `clip-path`, que ficam de fora
   * do layout e por isso não acordam o `ResizeObserver` que redimensionaria o
   * PTY. Trocar isto por altura é reintroduzir o `vim` reabrindo torto.
   */
  liveUsed?: number;
  /**
   * A lista de blocos está por cima (modo prompt, nada rodando). Com a lista
   * transparente da opção G, o xterm ocioso aparecia através dela — o cursor
   * vazado no topo do painel. Some por `opacity`, não por `visibility` nem
   * `display`: o textarea continua focável e o tamanho medido não muda.
   */
  covered?: boolean;
  /** Mede a saída em curso para {@link Props.liveUsed} — ver `usedFraction`. */
  onLiveRows?: (usedRows: number, totalRows: number, scrolled: boolean) => void;
  /**
   * Altura real de uma linha desenhada, em px.
   *
   * O corpo dos blocos usa este valor: calcular a partir de `lineHeight` dá
   * outro número, porque o xterm multiplica pela altura do glifo e o CSS pelo
   * `font-size`.
   */
  onLineHeight?: (px: number) => void;
  /**
   * Largura real de uma célula, em px — a mesma medida, no outro eixo.
   *
   * A estimativa de altura de um bloco precisa saber quantos caracteres cabem
   * na linha, porque o corpo do cartão quebra o texto. Medida pelo mesmo motivo
   * da altura: o avanço do glifo numa Nerd Font não é o que uma conta a partir
   * do `font-size` daria.
   */
  onCellWidth?: (px: number) => void;
  /**
   * Segurar as setas em vez de mandá-las ao PTY. Ver `swallowsArrow`.
   *
   * Vale só enquanto o tty entrega linhas: ali a seta não serve ao programa e
   * ainda é ecoada, virando `^[[A` na saída que o bloco grava no disco.
   */
  swallowArrows?: boolean;
  /**
   * Tabela de atalhos ativa (B2). Precisa pra o `attachCustomKeyEventHandler`
   * saber quando uma seta com modificador é atalho do APP (pane-nav,
   * prevSession/nextSession...) e não deve ir pro PTY, mesmo com
   * `swallowArrows` desligado (agente rodando). Default = tabela padrão da
   * plataforma, pro caso raro do prop faltar.
   */
  bindings?: Bindings;
  /**
   * O agente lendo o teclado neste painel — sessão gerenciada ou agente cru
   * detectado no shell —, ou `null`.
   *
   * Só serve a UMA regra: Enter com modificador vira os bytes que o composer
   * do agente entende (quebra de linha; Ctrl+Enter no Claude é o "manda já"
   * da fila — ver `ptyEnterFor`). Fica amarrado ao agente de propósito — num
   * `vim` a mesma tecla sairia do modo de inserção.
   */
  agentTui?: AgentRunner | null;
}

export function TerminalView({
  sessionId,
  visible,
  focused,
  rect,
  zoom,
  fullBleed = false,
  exited,
  reattaches,
  transport,
  connection,
  connectionFailure,
  knownHostsCommand,
  onReconnect,
  onEditHost,
  onBroadcastInput,
  onExit,
  onFocus,
  onPaste,
  onSearch,
  onAltScreen,
  readOnly,
  onReclaimFocus,
  onSplit,
  paneMenu,
  remoteNotice,
  paneCard,
  resumeNotice,
  previousVersion = false,
  elsewhere = false,
  remoteHost = null,
  remoteElsewhere = false,
  tailnetPresence = null,
  remoteEnded = null,
  remoteGuard = null,
  remoteAgentWait = null,
  remoteInstall = null,
  onOpenSettings,
  profileLogin = null,
  profileHint = null,
  agentAccountNotice = null,
  onEndPrevious,
  previousError = null,
  onReopenShell,
  onResumeAgent,
  onDismissResume,
  shellResumeNotice,
  onResumeShell,
  onDismissShellResume,
  authAlert,
  onDismissAuthAlert,
  approvalRequest,
  liveUsed,
  covered = false,
  onLiveRows,
  onLineHeight,
  onCellWidth,
  swallowArrows,
  bindings,
  agentTui,
}: Props) {
  // O onData é assinado uma vez no mount: sem ref, a rajada ficaria presa no
  // callback do primeiro render.
  const broadcastRef = useRef(onBroadcastInput);
  broadcastRef.current = onBroadcastInput;
  // Os handlers de consulta são assinados uma vez, no mount do xterm: sem ref
  // ficariam presos no transporte do primeiro render — que é sempre o cru,
  // porque o anúncio do modo de controle chega depois do login.
  const transportRef = useRef<SessionTransport>(transport ?? "raw");
  transportRef.current = transport ?? "raw";
  const containerRef = useRef<HTMLDivElement>(null);
  const termRef = useRef<Terminal | null>(null);
  const webglRef = useRef<WebglAddon | null>(null);
  const hasApprovalPanel = Boolean(approvalRequest) && !exited;
  const onFocusRef = useRef(onFocus);
  onFocusRef.current = onFocus;
  const onPasteRef = useRef(onPaste);
  onPasteRef.current = onPaste;
  const onAltScreenRef = useRef(onAltScreen);
  onAltScreenRef.current = onAltScreen;
  const onReclaimFocusRef = useRef(onReclaimFocus);
  onReclaimFocusRef.current = onReclaimFocus;
  const readOnlyRef = useRef(readOnly);
  readOnlyRef.current = readOnly;
  const showExitBannerRef = useRef<(() => void) | null>(null);
  const reattachesRef = useRef(false);
  reattachesRef.current = Boolean(reattaches);
  const visibleRef = useRef(visible);
  visibleRef.current = visible;
  const zoomRef = useRef(zoom ?? null);
  zoomRef.current = zoom ?? null;
  const applyZoomFontRef = useRef<((zoom: number) => void) | null>(null);
  const syncWebglRef = useRef<(() => void) | null>(null);
  const onLiveRowsRef = useRef(onLiveRows);
  onLiveRowsRef.current = onLiveRows;
  const onLineHeightRef = useRef(onLineHeight);
  onLineHeightRef.current = onLineHeight;
  const onCellWidthRef = useRef(onCellWidth);
  onCellWidthRef.current = onCellWidth;
  const measureLineHeightRef = useRef<(() => void) | null>(null);
  // Único caminho que compara `cols`/`rows` contra o PTY e avisa
  // `resizeSession` — todo fit() cru passa por aqui, nunca chama
  // `fit.fit()` sozinho. Ver D4 na tech-spec.
  const refitRef = useRef<(() => void) | null>(null);
  // Última geometria (por VALOR) em que o efeito de `[visible, rect]`
  // realmente refez o fit. `rect` é objeto literal novo a cada render do
  // App — comparar por identidade faria o fit rodar por frame.
  const lastFitVisibleRef = useRef(false);
  const lastFitRectRef = useRef<PaneRectStyle | null>(null);
  // O handler de tecla é assinado uma vez no mount: sem ref, ficaria preso no
  // valor do primeiro render e a seta pararia de acompanhar o modo do tty.
  const swallowArrowsRef = useRef(false);
  swallowArrowsRef.current = Boolean(swallowArrows);
  // Mesmo motivo do swallowArrowsRef acima: o handler de tecla é assinado
  // uma vez no mount, então sem ref a tabela de atalhos ficaria presa na do
  // primeiro render (B2).
  const bindingsRef = useRef<Bindings>(bindings ?? DEFAULT_BINDINGS);
  bindingsRef.current = bindings ?? DEFAULT_BINDINGS;
  // Mesmo motivo dos dois acima: o handler é assinado no mount, e um agente
  // que sobe DEPOIS (o `claude` que se digita no shell) precisa chegar aqui.
  const agentTuiRef = useRef<AgentRunner | null>(null);
  agentTuiRef.current = agentTui ?? null;
  const hoveredLinkRef = useRef<string | null>(null);
  // Dica "⌘+clique para abrir" sobre o link sob o mouse. Própria, e não o
  // `title` do container: com o mouse tracking do Claude o xterm refaz o link a
  // cada redesenho, e o `title` sumia e voltava antes de o balão aparecer.
  const [linkTip, setLinkTip] = useState<{
    uri: string;
    x: number;
    y: number;
  } | null>(null);
  const [menuHasSelection, setMenuHasSelection] = useState(false);
  const [menuMouseMode, setMenuMouseMode] = useState(false);
  const [menuLink, setMenuLink] = useState<string | null>(null);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;

    const revealLink = (uri: string) => {
      hoveredLinkRef.current = uri;
    };
    const clearLink = () => {
      hoveredLinkRef.current = null;
    };
    const openLink = (uri: string) => {
      // Caminho de arquivo abre no editor do TYBA, nunca no navegador.
      const file = parsePathUri(uri);
      if (file) {
        void openTerminalPath(file.path, file.line, {
          openInFiles: (path, line) => openEditorTab(path, line, { session: sessionId }),
          openExternal: async (path) => {
            const editor = await getPref(EDITOR_PREF_KEY).catch(() => null);
            await terminalOpenPathExternal(sessionId, path, editor || undefined);
          },
          notify: (input) => void pushToast(input),
          notifyError: (title, error) => void toastError(title, error),
          t: (key, options) => i18n.t(key, options),
        });
        return;
      }
      void openExternalUrl(uri);
    };
    const activateLink = (event: MouseEvent, uri: string) => {
      if (!hasOpenModifier(event, IS_MAC)) return;
      openLink(uri);
    };

    // A folha do terminal é acrílico (opção G): quem pinta o papel é a peça
    // em volta, e o xterm desenha por cima com fundo transparente — que ainda
    // carrega o RGB do papel, para o contraste mínimo medir contra ele.
    const initial = getTerminalTheme();
    const theme = { ...initial, background: transparentOf(initial.background) };
    // O papel de verdade, para responder `OSC 10/11;?` (ver o handler abaixo).
    let paper = initial;
    const terminators = new ColorQueryTerminators();
    const term = new Terminal({
      theme,
      allowTransparency: true,
      // Cor RGB/256 forçada pelo programa (o Monokai do `bat`) sem contraste
      // contra o papel é escurecida ou clareada até 4.5 — padrão do VS Code.
      minimumContrastRatio: MIN_CONTRAST,
      // A escolha das Configurações (Fonte do terminal), a mesma dos blocos.
      fontFamily: terminalFontFamily(getTerminalFont()),
      fontSize: defaultFontSize,
      lineHeight: defaultLineHeight,
      cursorBlink: true,
      allowProposedApi: true,
      scrollback: 10_000,
      rightClickSelectsWord: true,
      macOptionClickForcesSelection: true,
      macOptionIsMeta: false,
      ...(IS_WINDOWS ? { windowsPty: WINDOWS_PTY } : {}),
      linkHandler: {
        activate: (event, uri) => activateLink(event, uri),
        hover: (_event, uri) => revealLink(uri),
        leave: () => clearLink(),
        allowNonHttpProtocols: false,
      },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);

    const unicode11 = new Unicode11Addon();
    term.loadAddon(unicode11);
    term.unicode.activeVersion = "11";

    const search = new SearchAddon();
    term.loadAddon(search);

    const linkProvider = term.registerLinkProvider(
      createTerminalLinkProvider(
        term,
        {
          activate: activateLink,
          hover: (_event, uri) => revealLink(uri),
          leave: () => clearLink(),
        },
        { files: fileLinksEnabled },
      ),
    );

    // Consulta de terminal (DA, DSR, DECRQM, DECRQSS, XTWINOPS de relatório,
    // cor por OSC) num transporte de modo de controle: o tmux remoto JÁ
    // respondeu por conta própria e ainda encaminhou os bytes crus da consulta
    // até aqui. Responder de novo manda a resposta de volta como `send-keys` —
    // digitação no pane (`1;2c0;276;0c` no prompt; dentro do vim, comandos).
    // Os handlers ficam assinados a sessão inteira e consultam o transporte na
    // hora: assinar e desassinar a cada anúncio perderia a consulta que
    // chegasse no meio. `false` devolve a sequência ao handler padrão.
    const queryHandlers = [
      ...QUERY_SEQUENCES.map((q) =>
        q.kind === "dcs"
          ? term.parser.registerDcsHandler(q.id, (_data, params) =>
              silenceReply({
                transport: transportRef.current,
                kind: "dcs",
                id: q.id,
                params,
              }),
            )
          : term.parser.registerCsiHandler(q.id, (params) =>
              silenceReply({
                transport: transportRef.current,
                id: q.id,
                params,
              }),
            ),
      ),
      // Fora do controle, `OSC 10/11;?` recebe a cor do papel do tema: é por
      // ela que o Claude Code com tema "auto" escolhe claro ou escuro. Sai pelo
      // `onData`, o mesmo caminho da resposta do próprio xterm. O resto (OSC 4,
      // 12, lista de cores) continua com o xterm.
      ...COLOR_QUERY_OSC.map((ident) =>
        term.parser.registerOscHandler(ident, (data) => {
          const asks = (ident === 10 || ident === 11) && data === "?";
          const terminator = asks ? terminators.next() : "st";
          if (silenceOscReply({ transport: transportRef.current, ident, data })) {
            return true;
          }
          const reply = colorQueryReply({ ident, data, colors: paper, terminator });
          if (reply === null) return false;
          term.input(reply, false);
          return true;
        }),
      ),
    ];

    let disposed = false;
    let opened = false;
    // O primeiro fit de verdade já rodou. Antes dele o xterm está nos 80×24
    // de fábrica — numa aba escondida (`display:none`), até ela aparecer.
    let fitted = false;
    // O StrictMode (dev) monta → desmonta → remonta o efeito no mesmo tick. Se
    // `term.open()` rodar na montagem DESCARTÁVEL, o xterm agenda um `setTimeout`
    // interno de layout que dispara DEPOIS do dispose — e lê `dimensions` de um
    // renderer já morto (`RenderService._renderer.value` undefined → estoura em
    // `Viewport.syncScrollArea`), derrubando o terminal. Por isso adiamos o open
    // para um `requestAnimationFrame` e o cancelamos no cleanup: a montagem
    // descartável nunca chega a abrir o xterm. No Windows/WebView2 o timing bate
    // (por isso "nada, zero"); no mac não — mas o fix vale pros dois. O fit inicial
    // só roda se o elemento já tem tamanho; senão o ResizeObserver refaz.
    let openFrame = requestAnimationFrame(() => {
      openFrame = 0;
      if (disposed) return;
      term.open(el);
      markGesture("xterm_open");
      opened = true;
      syncWebglRef.current?.();
      // Por `refit()`, não `fit.fit()` cru: é o único jeito do PTY saber o
      // tamanho inicial sem esperar os ~80ms de debounce do ResizeObserver.
      // Ver D4 na tech-spec — todo fit avisa o PTY.
      refitRef.current?.();
      // Mede já na abertura: os blocos precisam da altura da linha desde o
      // primeiro render, e esperar o `onRender` deixaria a lista com a altura
      // provisória enquanto nenhum comando rodasse.
      measureLineHeightRef.current?.();
    });

    registerTerm(sessionId, { term, search });

    el.style.backgroundColor = theme.background ?? "";
    const offTheme = onTerminalThemeChange((next) => {
      paper = next;
      const themed = { ...next, background: transparentOf(next.background) };
      term.options.theme = themed;
      el.style.backgroundColor = themed.background;
    });

    termRef.current = term;

    const bufferSub = term.buffer.onBufferChange((buffer) => {
      onAltScreenRef.current?.(buffer.type === "alternate");
    });

    // A seta morre aqui quando o tty está em modo linha — ver `swallowsArrow`.
    //
    // No evento de TECLADO, não no `onData`: ali a seta já virou `\x1b[A`, que
    // é indistinguível de um ESC vindo de paste ou de rajada. Barrar por bytes
    // engoliria escape legítimo de outra origem.
    //
    // B2: antes desta checagem, uma seta com modificador que bate um atalho
    // do app (pane-nav Ctrl+Alt+Seta, prevSession/nextSession Ctrl+Shift+
    // Seta, resize de painel Ctrl+Alt+Shift+Seta...) só olhava `isArrowKey`
    // — ignorava os modificadores — e com agente rodando (`swallowArrows`
    // false) voltava `true`: o xterm mandava pro PTY e o Claude comia a
    // tecla antes do listener de `keydown` do App (que decide o atalho)
    // rodar. `keydownGoesToPty` reconhece QUALQUER combo gravado na tabela
    // ativa (`isBoundCombo`) OU o chord de resize (`isPaneResizeChord`, que
    // fica FORA do mapa `Bindings` — review r1 v0.6.2) — devolver `false`
    // aqui não manda a tecla pro PTY, mas o evento de DOM continua subindo
    // pro listener do App normalmente (`attachCustomKeyEventHandler` só
    // decide o que o xterm faz, não `stopPropagation`).
    term.attachCustomKeyEventHandler((event) => {
      if (event.type !== "keydown") return true;
      // Enter com modificador no composer do agente (quebra de linha, ou o
      // Ctrl+Enter "manda já" do Claude). Antes do resto porque é a ÚNICA
      // regra que troca os bytes em vez de só decidir se eles saem: o xterm
      // mandaria `\r` (= enviar) para os três modificadores.
      const enterBytes = readOnlyRef.current
        ? null
        : ptyEnterFor(event, agentTuiRef.current);
      if (enterBytes !== null) {
        event.preventDefault();
        // Mesmo caminho do `onData` abaixo, broadcast incluso: é digitação
        // como qualquer outra, e num conjunto de sessões tem que chegar a
        // todas.
        if (!broadcastRef.current?.(enterBytes)) {
          void writeToSession(sessionId, enterBytes).catch(() => {});
        }
        return false;
      }
      return keydownGoesToPty(
        event,
        bindingsRef.current,
        swallowArrowsRef.current,
      );
    });

    const dataSub = term.onData((data) => {
      // Broadcast intercepta antes do PTY: a tecla vai para o conjunto inteiro,
      // e o Enter passa pelo core (que barra vermelho sem confirmação).
      if (broadcastRef.current?.(data)) return;
      void writeToSession(sessionId, data).catch(() => {});
    });

    void document.fonts.load('12px "Symbols Nerd Font Mono"').then((faces) => {
      if (!disposed && opened && faces.length > 0) term.clearTextureAtlas();
    });
    let holdsAttachment = false;
    const unlisteners: Array<() => void> = [];
    const addUnlistener = (un: () => void) => {
      if (disposed) un();
      else unlisteners.push(un);
    };
    const releaseAttachment = () => {
      if (!holdsAttachment) return;
      holdsAttachment = false;
      void detachSession(sessionId).catch(() => {});
    };

    // O xterm mede o glifo UMA VEZ, no `term.open()`, e não tem hook de
    // font-load: se a JetBrains Mono embarcada ainda não tinha terminado de
    // carregar naquele instante, ele fica preso na métrica do fallback pelo
    // resto da sessão. Reatribuir a option força o `CharSizeService` interno
    // a remedir — mas o setter do xterm ignora valor IGUAL ao atual (não
    // dispara nada), por isso o vai-e-volta: o espaço extra é invisível pro
    // CSS (trailing whitespace num valor de `font-family` é ignorado), mas
    // muda a STRING o bastante pra passar no `!==` do xterm duas vezes. Ver
    // D2 na tech-spec.
    const forceRemeasure = () => {
      if (disposed || !opened) return;
      const family = term.options.fontFamily;
      term.options.fontFamily = `${family} `;
      term.options.fontFamily = family;
      term.clearTextureAtlas();
      refitRef.current?.();
    };
    void document.fonts.ready.then(forceRemeasure);
    // `ready` cobre o carregamento em curso na abertura; famílias que só
    // entram em uso depois (bold/italic do primeiro texto nesse peso, por
    // exemplo) dependem deste evento, que dispara a cada lote que termina.
    const onFontsLoadingDone = () => forceRemeasure();
    document.fonts.addEventListener("loadingdone", onFontsLoadingDone);

    // Sem escala fracionária (GNOME 1.25/1.5/1.75) ou ao arrastar a janela
    // entre monitores, `css.cell.height` muda até 0,8px/linha — ~1 linha
    // inteira a cada ~30 — e NADA acorda: o container não muda de tamanho
    // CSS, o `ResizeObserver` não dispara, e a última linha some sob o
    // `overflow-hidden`. `matchMedia("(resolution: <dpr>dppx)")` é o padrão
    // canônico pra ouvir DPR: a query só dispara UMA VEZ (fica falsa depois),
    // por isso se re-arma a cada disparo com o DPR atual. Ver D3 na tech-spec.
    let dprQuery: MediaQueryList | null = null;
    const armDprListener = () => {
      dprQuery = window.matchMedia(
        `(resolution: ${window.devicePixelRatio}dppx)`,
      );
      dprQuery.addEventListener("change", onDprChange);
    };
    const onDprChange = () => {
      dprQuery?.removeEventListener("change", onDprChange);
      forceRemeasure();
      armDprListener();
    };
    armDprListener();
    addUnlistener(() => {
      document.fonts.removeEventListener("loadingdone", onFontsLoadingDone);
      dprQuery?.removeEventListener("change", onDprChange);
    });

    const attached = (async () => {
      // A foto do `attach` foi tirada na grade do core, que o `attach`
      // devolve. Até ele responder, a saída espera: sem o fit (aba escondida
      // no boot, o religar do daemon), o xterm adota essa grade antes de
      // pintar — nos 80×24 de fábrica a foto sai torta (o CUP para na borda)
      // e o fit depois não conserta. Ver o teste
      // `a_foto_do_religar_so_fica_certa_na_grade_que_o_attach_devolve`.
      let held: Uint8Array[] | null = [];
      addUnlistener(
        await onPtyOutput(sessionId, (bytes) => {
          if (disposed) return;
          terminators.feed(bytes);
          if (held) held.push(bytes);
          else term.write(bytes);
        }),
      );
      if (disposed) return;
      try {
        const grid = await attachSession(sessionId);
        holdsAttachment = true;
        if (!fitted && (term.cols !== grid.cols || term.rows !== grid.rows)) {
          term.resize(grid.cols, grid.rows);
        }
      } finally {
        const queued = held;
        held = null;
        if (!disposed) for (const bytes of queued) term.write(bytes);
      }
      if (disposed) releaseAttachment();
    })().catch(() => {});

    let exitBannerShown = false;
    const showExitBanner = () => {
      void attached.then(() => {
        if (disposed || exitBannerShown || reattachesRef.current) return;
        exitBannerShown = true;
        term.write(`\r\n\x1b[2m${i18n.t("sessionEnded")}\x1b[0m\r\n`);
      });
    };
    showExitBannerRef.current = showExitBanner;

    void onPtyExit(sessionId, () => {
      void attached.then(() => {
        if (disposed) return;
        showExitBanner();
        onExit?.();
      });
    }).then(addUnlistener);

    // Mede a saída do comando em curso para recortar a faixa ao vivo na altura
    // dela. `cursorY` sozinho mente quando o programa reposiciona o cursor
    // ACIMA da última linha que escreveu — barra de progresso que volta pro
    // início da linha com `\r`, por exemplo. `baseY > 0` significa que a
    // saída passou da tela e não há o que recortar.
    //
    // Só reporta quando o número muda: `onRender` dispara a cada repintura, e
    // um evento por repintura atravessaria o React inteiro a cada linha de
    // saída — o core já disputa CPU com os agentes.
    let lastUsed = -1;
    let lastTotal = -1;
    let lastScrolled: boolean | null = null;
    // Índice (0-based, relativo à VIEWPORT — a mesma unidade de cursorY) da
    // última linha com texto, de baixo pra cima. Só roda quando não está
    // `scrolled` (aí a conta satura em 1 de qualquer jeito) e no tick
    // batched do `onRender` — nunca por byte.
    //
    // `getLine` recebe índice ABSOLUTO no buffer (baseY + y), não o da
    // viewport: hoje `baseY` é sempre 0 neste ramo (`scrolled` cobre o
    // resto), mas escrever a conta certa evita a mina pra quando um caminho
    // futuro chamar isto com `scrolled === true`.
    const lastNonEmptyRow = (): number => {
      const buffer = term.buffer.active;
      for (let y = term.rows - 1; y >= 0; y--) {
        const line = buffer.getLine(buffer.baseY + y);
        if (line && nonEmptyLine(line)) return y;
      }
      return -1;
    };
    const measureLive = () => {
      const report = onLiveRowsRef.current;
      if (!report) return;
      const buffer = term.buffer.active;
      const scrolled = buffer.baseY > 0;
      const cursorRow = buffer.cursorY;
      // `usedRowsFromLastLine` é um `max(cursorRow, lastNonEmptyRow)`, e
      // `lastNonEmptyRow` nunca passa de `rows - 1` — o próprio índice
      // máximo da viewport. Se o cursor JÁ está lá, o scan não tem como
      // mudar o resultado (ver o teste "última linha POSSÍVEL" em
      // `liveSeam.test.ts`), então pula: `onRender` dispara a cada piscar
      // de cursor, sem saída nova nenhuma, e sem este atalho cada piscar
      // varria a viewport inteira célula por célula. Ver MINOR A, rodada 2
      // de review.
      const used =
        scrolled || cursorRow === term.rows - 1
          ? cursorRow + 1
          : usedRowsFromLastLine(cursorRow, lastNonEmptyRow());
      if (used === lastUsed && term.rows === lastTotal && scrolled === lastScrolled) {
        return;
      }
      lastUsed = used;
      lastTotal = term.rows;
      lastScrolled = scrolled;
      report(used, term.rows, scrolled);
    };
    // A altura real de uma linha, medida do que o xterm desenhou.
    //
    // Não dá para calcular: o CSS multiplica `lineHeight` pelo `font-size`, o
    // xterm multiplica pela altura MEDIDA do glifo — numa Nerd Font, ~1,33x o
    // tamanho nominal. Mesmo 1.35 nos dois lados, alturas diferentes. O corpo
    // do bloco é a mesma saída que estava aqui e precisa da altura de verdade.
    let lastLineH = 0;
    let lastCellW = 0;
    const measureLineHeight = () => {
      // `.xterm-screen`, não `.xterm-rows`: com o renderer WebGL as linhas são
      // desenhadas num canvas e a camada de divs fica sem altura. A tela tem
      // sempre `rows * altura da célula`, com ou sem WebGL.
      const screen = term.element?.querySelector(".xterm-screen");
      if (!screen || term.rows <= 0) return;
      const box = screen.getBoundingClientRect();
      // No nó do grafo a caixa vem na escala da tela (fonte `base × zoom`); os
      // blocos ao lado dela medem em px de layout, sob a escala do canvas.
      const z = zoomRef.current ?? 1;
      const h = box.height / term.rows / z;
      if (h > 0 && Math.abs(h - lastLineH) >= 0.05) {
        lastLineH = h;
        onLineHeightRef.current?.(h);
      }
      // A largura da célula sai da MESMA caixa: a estimativa de altura de um
      // bloco depende de quantos caracteres cabem na linha, e o corpo do cartão
      // usa esta fonte.
      if (term.cols <= 0) return;
      const w = box.width / term.cols / z;
      if (w <= 0 || Math.abs(w - lastCellW) < 0.05) return;
      lastCellW = w;
      onCellWidthRef.current?.(w);
    };
    measureLineHeightRef.current = measureLineHeight;
    const lineHeightMeter = term.onRender(measureLineHeight);
    addUnlistener(() => lineHeightMeter.dispose());

    const liveMeter = term.onRender(measureLive);
    addUnlistener(() => liveMeter.dispose());

    let lastCols = -1;
    let lastRows = -1;
    let timer: number | null = null;
    // Fonte de preferência do dono. No nó do grafo a grade sai dela (o fit em
    // 100%) e o desenho vai na fonte do zoom.
    let baseFont = defaultFontSize;
    // Fonte do zoom: a grade fixa tem de caber na caixa da tela.
    const applyZoomFont = (z: number) => {
      if (!opened) return;
      const sb = scrollbarWidth(term);
      nodeFontSize(
        baseFont,
        z,
        { cols: term.cols, rows: term.rows },
        { w: el.clientWidth - sb, h: el.clientHeight },
        (size) => {
          term.options.fontSize = size;
          return renderedCell(term) ?? { w: 0, h: 0 };
        },
      );
    };
    applyZoomFontRef.current = applyZoomFont;
    // O fit do nó: a célula na fonte base sobre a caixa do pai (px de layout,
    // iguais em qualquer zoom) — as mesmas cols/rows que o fit dá em 100%.
    const fitNode = (z: number): boolean => {
      const host = el.parentElement;
      if (!host) return false;
      term.options.fontSize = baseFont;
      const cell = renderedCell(term);
      if (!cell) return false;
      const grid = nodeGrid(
        { w: host.clientWidth, h: host.clientHeight },
        cell,
        scrollbarWidth(term),
      );
      if (grid.cols !== term.cols || grid.rows !== term.rows) {
        term.resize(grid.cols, grid.rows);
      }
      applyZoomFont(z);
      return true;
    };
    const refit = () => {
      // `refit()` agora é chamado de 4 pontos, não só do próprio
      // `setTimeout` de 80ms do ResizeObserver — sem cancelar o timer
      // pendente aqui, um chamador direto (font-load, DPR) zera `timer` sem
      // desarmar o `setTimeout` real, que dispara depois e refaz o fit de
      // novo pro MESMO evento de geometria. Dois fits pra um evento só é o
      // padrão que já reabriu o vim com altura errada.
      if (timer !== null) {
        window.clearTimeout(timer);
        timer = null;
      }
      if (!opened) return; // o rAF de open ainda não rodou — nada a ajustar
      if (el.offsetWidth === 0 || el.offsetHeight === 0) return;
      const buffer = term.buffer.active;
      const wasAtBottom = buffer.viewportY === buffer.baseY;
      try {
        if (zoomRef.current === null) fit.fit();
        else if (!fitNode(zoomRef.current)) return;
      } catch {
        return; // dimensões ainda não prontas — o ResizeObserver refaz
      }
      fitted = true;
      markGesture("fit");
      if (term.cols !== lastCols || term.rows !== lastRows) {
        const rowsChanged = term.rows !== lastRows;
        const cols = term.cols;
        const rows = term.rows;
        if (wasAtBottom && rowsChanged) term.scrollToBottom();
        // `lastCols`/`lastRows` só avançam depois do PTY CONFIRMAR — não no
        // disparo da chamada. `resize_session` devolve NotFound se o PTY
        // ainda não estiver no pool (pty/mod.rs `resize`); gravar antes e
        // engolir a rejeição faria o xterm achar que o PTY já sabe do
        // tamanho novo quando na verdade não sabe, e nenhum fit futuro
        // tentaria de novo — PTY preso na geometria do spawn, wrap errado,
        // últimas linhas perdidas, o próprio sintoma da entrega.
        void resizeSession(sessionId, cols, rows)
          .then(() => {
            lastCols = cols;
            lastRows = rows;
          })
          .catch((error) => {
            // "pty not found" (pty/mod.rs PtyError::NotFound) é o caso
            // coberto pelo comentário acima: PTY ainda não está no pool, o
            // retry silencioso no próximo evento de fit resolve. QUALQUER
            // outro erro (PtyError::Open/Spawn/Io — master.resize falhou de
            // verdade) é permanente: lastCols/lastRows nunca avançam, todo
            // fit futuro tenta de novo sem sinal nenhum, e o usuário vê
            // wrap errado sem saber que o PTY travou — o próprio sintoma da
            // entrega, silenciado. Sem UI (não é vermelho, é diagnóstico):
            // só para de engolir cego.
            const message = String(error);
            if (message.includes("pty not found")) return;
            console.warn(
              `[terminal] resize_session falhou para ${sessionId}:`,
              error,
            );
          });
      }
    };
    // Único ponto de saída deste efeito para fora dele: o efeito de
    // `[visible, rect]`, abaixo, chama por aqui — nunca `fit.fit()` cru. Ver
    // D4 na tech-spec: todo fit avisa o PTY.
    refitRef.current = refit;
    // Outra janela (⌘⇧N) mostra as mesmas sessões e redimensiona os mesmos
    // PTYs: ao voltar para esta, o `lastCols`/`lastRows` daqui já não é o do
    // PTY. Ao ganhar foco, o pane visível esquece o último tamanho e reenvia o
    // seu — um envio por evento; tamanho igual o core ignora sem SIGWINCH
    // (`PtyPool::resize` em pty/mod.rs). Só o `focus` da própria janela: o de
    // elemento não borbulha, mas o alvo confere.
    const onWindowFocus = (e: FocusEvent) => {
      if (e.target !== window || !visibleRef.current) return;
      lastCols = -1;
      lastRows = -1;
      refit();
    };
    const schedule = () => {
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(refit, 80);
      markGesture("fit_agendado");
    };
    const syncWebgl = () => {
      if (disposed || !opened) return;
      if (visibleRef.current) {
        if (webglRef.current) return;
        webglRef.current = loadWebgl(term, () => {
          webglRef.current = null;
          refit();
        });
        if (webglRef.current) refit();
      } else if (webglRef.current) {
        disposeWebgl(webglRef.current);
        webglRef.current = null;
      }
    };
    syncWebglRef.current = syncWebgl;
    const ro = new ResizeObserver(schedule);
    ro.observe(el);
    const onRelayout = () => schedule();
    const onFontSize = (e: Event) => {
      const size = (e as CustomEvent<number>).detail;
      if (typeof size === "number" && size >= 10 && size <= 20) {
        baseFont = size;
        if (zoomRef.current === null) term.options.fontSize = size;
        schedule();
      }
    };
    const onLineHeight = (e: Event) => {
      const value = (e as CustomEvent<number>).detail;
      if (typeof value !== "number" || value === term.options.lineHeight) return;
      term.options.lineHeight = value;
      schedule();
    };
    const onTerminalFont = (e: Event) => {
      const family = (e as CustomEvent<string>).detail;
      if (typeof family !== "string" || family === term.options.fontFamily) return;
      term.options.fontFamily = family;
      term.clearTextureAtlas();
      schedule();
    };
    const onMouseDown = () => onFocusRef.current?.();
    // Clique para selecionar continua funcionando; clique "para posicionar o
    // cursor" devolve o foco a quem de fato edita a linha.
    const onMouseUp = () => {
      if (!readOnlyRef.current) return;
      if (term.hasSelection()) return;
      onReclaimFocusRef.current?.();
    };
    // O link sob o mouse, lido do buffer — não do Linkifier do xterm, que
    // perde o link quando o programa redesenha a linha. O link de OSC 8 só o
    // xterm conhece: fica no `hoveredLinkRef` pelo `linkHandler`.
    const cellOf = (e: MouseEvent): { x: number; y: number } | null => {
      const screen = term.element?.querySelector(".xterm-screen");
      if (!screen) return null;
      const cell = cellAtPoint(e, screen.getBoundingClientRect(), term.cols, term.rows);
      if (!cell) return null;
      return { x: cell.col + 1, y: term.buffer.active.viewportY + cell.row + 1 };
    };
    const linkAt = (e: MouseEvent): string | null => {
      const at = cellOf(e);
      if (!at) return null;
      const hit = linksAtBufferLine(term, at.y, fileLinksEnabled()).find((l) =>
        rangeContains(l.range, at.x, at.y),
      );
      return hit?.uri ?? hoveredLinkRef.current;
    };
    let tipUri: string | null = null;
    let tipCell = "";
    const setArmed = (armed: boolean) => {
      el.classList.toggle("tyba-link-armed", armed && tipUri !== null);
    };
    const onLinkMove = (e: MouseEvent) => {
      // Só relê o buffer quando o mouse muda de célula: o `mousemove` dispara
      // a cada pixel, e cada leitura percorre as linhas vizinhas.
      const at = e.buttons === 0 ? cellOf(e) : null;
      const key = at ? `${at.x}:${at.y}` : "";
      if (key !== tipCell) {
        tipCell = key;
        const uri = at ? linkAt(e) : null;
        if (uri !== tipUri) {
          tipUri = uri;
          setLinkTip(uri ? { uri, x: e.clientX, y: e.clientY } : null);
        }
      }
      setArmed(hasOpenModifier(e, IS_MAC));
    };
    const onLinkLeave = () => {
      tipUri = null;
      tipCell = "";
      setLinkTip(null);
      setArmed(false);
    };
    const onModifierKey = (e: KeyboardEvent) => {
      if (tipUri !== null) setArmed(hasOpenModifier(e, IS_MAC));
    };
    // ⌘+clique (Ctrl+clique fora do mac) abre ANTES de o xterm ver o clique:
    // em captura no container, que é ancestral do xterm. Com o mouse tracking
    // ligado o xterm mandaria o clique ao programa; sem ele o Linkifier abriria
    // de novo no mouseup — por isso o mouseup desse clique também morre aqui.
    let swallowUp = false;
    const onLinkDown = (e: MouseEvent) => {
      swallowUp = false;
      const uri = hasOpenModifier(e, IS_MAC) ? linkAt(e) : null;
      if (!opensLinkOnMouseDown(e, IS_MAC, uri !== null) || uri === null) return;
      e.preventDefault();
      e.stopPropagation();
      swallowUp = true;
      onFocusRef.current?.();
      openLink(uri);
    };
    const onLinkUp = (e: MouseEvent) => {
      if (!swallowUp) return;
      swallowUp = false;
      e.preventDefault();
      e.stopPropagation();
    };
    const onNativePaste = (e: ClipboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (nativePasteSuppressed()) return;
      // Arquivo copiado no Finder/Explorer: o sistema põe também o NOME como
      // texto, e colar esse texto perderia o caminho. Com arquivo na área de
      // transferência quem decide é o core, igual ao ⌘V do TYBA.
      const types = Array.from(e.clipboardData?.types ?? []);
      const hasFiles = types.includes("Files") || types.includes("text/uri-list");
      const text = hasFiles ? "" : (e.clipboardData?.getData("text") ?? "");
      if (text) {
        onPasteRef.current?.(sessionId, text);
        return;
      }
      // Sem texto (imagem ou arquivo): o core lê e devolve o caminho.
      void readClipboardPaste()
        .then((paste) => {
          if (paste) onPasteRef.current?.(sessionId, paste.text, paste.insert);
        })
        .catch(() => {});
    };
    window.addEventListener(RELAYOUT_EVENT, onRelayout);
    window.addEventListener(FONT_SIZE_EVENT, onFontSize);
    window.addEventListener(LINE_HEIGHT_EVENT, onLineHeight);
    window.addEventListener(TERMINAL_FONT_EVENT, onTerminalFont);
    el.addEventListener("mousedown", onMouseDown);
    el.addEventListener("mouseup", onMouseUp);
    el.addEventListener("paste", onNativePaste, true);
    el.addEventListener("mousedown", onLinkDown, true);
    el.addEventListener("mouseup", onLinkUp, true);
    el.addEventListener("mousemove", onLinkMove, true);
    el.addEventListener("mouseleave", onLinkLeave);
    window.addEventListener("keydown", onModifierKey, true);
    window.addEventListener("keyup", onModifierKey, true);
    window.addEventListener("focus", onWindowFocus);

    return () => {
      disposed = true;
      if (openFrame) cancelAnimationFrame(openFrame);
      releaseAttachment();
      if (timer !== null) window.clearTimeout(timer);
      ro.disconnect();
      window.removeEventListener(RELAYOUT_EVENT, onRelayout);
      window.removeEventListener(FONT_SIZE_EVENT, onFontSize);
      window.removeEventListener(LINE_HEIGHT_EVENT, onLineHeight);
      window.removeEventListener(TERMINAL_FONT_EVENT, onTerminalFont);
      el.removeEventListener("mousedown", onMouseDown);
    el.removeEventListener("mouseup", onMouseUp);
      el.removeEventListener("paste", onNativePaste, true);
      el.removeEventListener("mousedown", onLinkDown, true);
      el.removeEventListener("mouseup", onLinkUp, true);
      el.removeEventListener("mousemove", onLinkMove, true);
      el.removeEventListener("mouseleave", onLinkLeave);
      window.removeEventListener("keydown", onModifierKey, true);
      window.removeEventListener("keyup", onModifierKey, true);
      window.removeEventListener("focus", onWindowFocus);
      offTheme();
      linkProvider.dispose();
      queryHandlers.forEach((h) => h.dispose());
      bufferSub.dispose();
      dataSub.dispose();
      unlisteners.forEach((un) => un());
      unregisterTerm(sessionId);
      showExitBannerRef.current = null;
      syncWebglRef.current = null;
      refitRef.current = null;
      applyZoomFontRef.current = null;
      disposeWebgl(webglRef.current);
      webglRef.current = null;
      term.dispose();
      termRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId]);

  useEffect(() => {
    if (!exited) return;
    const timer = window.setTimeout(
      () => showExitBannerRef.current?.(),
      EXIT_BANNER_SETTLE_MS,
    );
    return () => window.clearTimeout(timer);
  }, [exited, sessionId]);

  useEffect(() => {
    const term = termRef.current;
    if (!term) return;
    term.options.disableStdin = Boolean(readOnly);
  }, [readOnly]);

  useEffect(() => {
    const term = termRef.current;
    if (!term) return;
    // Com painel vermelho aberto o teclado é dele (foco no Negar); quando o
    // pedido se resolve, `hasApprovalPanel` volta a false e o xterm recupera.
    if (focused && visible && !readOnly && !hasApprovalPanel) term.focus();
    syncWebglRef.current?.();
  }, [focused, visible, readOnly, hasApprovalPanel]);

  // Zoom do canvas mudou: só a fonte acompanha (a grade fica). O
  // ResizeObserver ainda refaz o fit do nó, que dá a mesma grade.
  useEffect(() => {
    if (zoom !== undefined) applyZoomFontRef.current?.(zoom);
  }, [zoom]);

  // Ao ficar visível (troca de aba), o container sai de `display:none` e ganha
  // tamanho, mas o canvas do xterm ainda está nas dimensões antigas — a CSS o
  // estica até o ResizeObserver refazer o fit (com debounce de 80ms). Refaz o fit
  // e re-renderiza JÁ (no próximo frame) pra não aparecer o frame esticado.
  //
  // `rect` é objeto literal novo A CADA render do App, que re-renderiza a
  // ~60Hz durante um comando — sem o guard de igualdade por VALOR abaixo,
  // este efeito rodaria (fit + getComputedStyle síncrono + refresh) a cada
  // frame, não só quando o painel muda de geometria de verdade. Ver D5 na
  // tech-spec.
  useEffect(() => {
    if (!visible) {
      lastFitVisibleRef.current = false;
      return;
    }
    const term = termRef.current;
    const el = containerRef.current;
    if (!term || !el) return;
    // `visible` já é `true` neste ponto (early return acima cobre o `false`)
    // — a metade que importa é só `lastFitVisibleRef.current`: se o último
    // fit aplicado já era visível, só o valor de `rect` decide.
    const unchanged =
      lastFitVisibleRef.current && sameRect(lastFitRectRef.current, rect);
    if (unchanged) return;
    const raf = requestAnimationFrame(() => {
      if (el.offsetWidth === 0 || el.offsetHeight === 0) return;
      // Por `refit()`, não `fit.fit()` cru: fecha o mesmo caminho que avisa
      // o PTY. Ver D4 na tech-spec.
      refitRef.current?.();
      term.refresh(0, term.rows - 1);
      // Só marca "visto" DEPOIS do fit ter rodado de verdade — nunca antes
      // de agendar o rAF. O core flusha PTY a cada 8-16ms (princípio 3): dois
      // renders no mesmo frame cancelam o rAF do primeiro no cleanup do
      // segundo, e se a marca já tivesse sido gravada na hora de agendar, o
      // segundo render veria "unchanged" (mesmo valor já visto) e desistiria
      // sem reagendar — o fit nunca rodaria, e sem mudança de tamanho CSS
      // (só `top`) o ResizeObserver nem dispara pra corrigir depois.
      lastFitVisibleRef.current = visible;
      lastFitRectRef.current = rect;
    });
    return () => cancelAnimationFrame(raf);
  }, [visible, rect]);

  // A parte de baixo do terminal que fica escondida, em fração da altura dele.
  // A MESMA fração serve para descer o terminal e para cortá-lo: por isso a
  // parte visível cai exatamente onde a lista de blocos termina.
  const hidden = liveUsed === undefined ? 0 : hiddenFraction(liveUsed);
  // Padding vertical desta caixa, que as linhas NÃO ocupam. Sai de `calc`, com
  // `100%` sendo a altura do próprio elemento — assim a conta segue certa se o
  // painel mudar de tamanho, sem virar número mágico aqui. Ver `padSlackPx`.
  const padY = `${LIVE_PAD_Y_PX}px`;
  const liveClip: React.CSSProperties =
    hidden <= 0 || !rect
      ? {}
      : {
          // Desce por `top`, NÃO por `transform`.
          //
          // Os dois deixam o tamanho intacto — que é o que o `ResizeObserver`
          // observa e o que viraria `resizeSession` —, mas `transform` promove o
          // elemento a camada composta e o canvas WebGL do xterm passa a ser
          // rasterizado numa textura que ignora o pixel ratio da tela: o texto
          // ao vivo sai granulado ao lado dos cartões, mesma fonte e tudo.
          //
          // Para BAIXO porque a saída é escrita a partir do topo do terminal:
          // quem precisa encostar no fim do painel é a borda de cima.
          top: `calc(${rect.top}% + (${rect.height}% - ${padY}) * ${hidden})`,
          // E o corte é embaixo, onde estão as linhas que o comando não usou.
          clipPath: `inset(0 0 calc((100% - ${padY}) * ${hidden}) 0)`,
        };

  const selection = () => termRef.current?.getSelection() ?? "";

  const copySelection = (asMarkdown: boolean) => {
    const text = selection();
    if (!text) return;
    const payload = asMarkdown ? `\`\`\`\n${text}\n\`\`\`` : text;
    void writeClipboardText(payload).catch(() => {});
  };

  const pasteFromMenu = () => {
    void readClipboardPaste()
      .then((paste) => {
        if (paste) onPasteRef.current?.(sessionId, paste.text, paste.insert);
      })
      .catch(() => {});
  };

  // Review round 1, Fix 2: uma sessão SAÍDA que morreu por auth precisa
  // mostrar a razão junto do convite de retomar, não só "retomar conversa"
  // sem dizer por quê -- ver `exitedSessionNotice`. A razão tem prioridade
  // (tone red) quando existe; sem ela, cai no convite puro de sempre.
  const bar = exitedBar(
    previousVersion,
    exitedSessionNotice(authAlert?.kind ?? null, resumeNotice ?? null),
    Boolean(onReopenShell),
    elsewhere,
  );
  const exitedNotice = bar?.kind === "exited" ? bar.notice : null;

  return (
    <>
    {remoteNotice && rect && visible && !exited && (
      <SessionNoticeBar
        rect={rect}
        tone={remoteNotice.tone}
        message={i18n.t(remoteNotice.messageKey, remoteNotice.params)}
      />
    )}
    {tailnetPresence && rect && visible && !exited && (
      // Aviso de acesso, não dica: sem "Entendi", fica enquanto ele estiver ali.
      <SessionNoticeBar
        rect={rect}
        tone="cyan"
        message={tailnetPresence.message}
        actionLabel={i18n.t("tailnetDrop")}
        onAction={tailnetPresence.onDrop}
      />
    )}
    {profileLogin && rect && visible && !exited && (
      <SessionNoticeBar
        rect={rect}
        tone="cyan"
        message={i18n.t("profileLoginNotice", { name: profileLogin.name })}
        actionLabel={i18n.t("profileBackToSettings")}
        onAction={profileLogin.onBack}
      />
    )}
    {profileHint && rect && visible && !exited && (
      <SessionNoticeBar
        rect={rect}
        tone="cyan"
        message={i18n.t("profileHintNotice", { name: profileHint.name })}
        actionLabel={i18n.t(profileHint.pinned ? "profileHintBackToAuto" : "profileHintReopen")}
        onAction={profileHint.onReopen}
        dismissLabel={i18n.t("profileHintDismiss")}
        onDismiss={profileHint.onDismiss}
      />
    )}
    {agentAccountNotice && rect && visible && !exited && (
      <AgentAccountNotice
        rect={rect}
        agent={agentAccountNotice.agent}
        runsIn={agentAccountNotice.runsIn}
        folderOf={agentAccountNotice.folderOf}
        onDismiss={agentAccountNotice.onDismiss}
      />
    )}
    {remoteHost && remoteElsewhere && rect && visible && !exited && (
      <SessionNoticeBar
        rect={rect}
        tone="amber"
        message={i18n.t("remoteElsewhereNotice")}
      />
    )}
    {remoteHost && remoteGuard && rect && visible && !exited && (
      <SessionNoticeBar
        rect={rect}
        tone={remoteGuard.bar === "hooked" ? "green" : "amber"}
        message={i18n.t(
          remoteGuard.bar === "hooked"
            ? "remoteGuardHooked"
            : remoteGuard.bar === "codex"
              ? "remoteGuardCodex"
              : "remoteGuardNotice",
          { host: remoteHost },
        )}
        actionLabel={i18n.t("remoteGuardGotIt")}
        onAction={remoteGuard.onGotIt}
        dismissLabel={
          remoteGuard.bar === "hooked"
            ? undefined
            : i18n.t("remoteGuardQuiet", { host: remoteHost })
        }
        onDismiss={remoteGuard.bar === "hooked" ? undefined : remoteGuard.onQuiet}
      />
    )}
    {remoteHost && remoteEnded && rect && visible && exited && (
      <SessionNoticeBar
        rect={rect}
        tone="cyan"
        message={
          remoteEnded.code === null
            ? i18n.t("remoteEndedNotice", { host: remoteHost })
            : i18n.t("remoteEndedNoticeCode", { host: remoteHost, code: remoteEnded.code })
        }
        actionLabel={i18n.t("remoteEndedReopen")}
        onAction={remoteEnded.onReopen}
      />
    )}
    {paneCard && rect && visible && !exited && (
      <div
        className="pointer-events-none z-10 flex flex-col justify-end [&>*]:pointer-events-auto"
        style={{
          position: "absolute",
          left: `${rect.left}%`,
          top: `${rect.top}%`,
          width: `${rect.width}%`,
          height: `${rect.height}%`,
        }}
      >
        {paneCard}
      </div>
    )}
    {shellResumeNotice && rect && visible && !exited && (
      <SessionNoticeBar
        rect={rect}
        tone="cyan"
        message={i18n.t("shellResumeNotice")}
        actionLabel={onResumeShell ? i18n.t("shellResume") : undefined}
        onAction={onResumeShell}
        dismissLabel={onDismissShellResume ? i18n.t("agentResumeIgnore") : undefined}
        onDismiss={onDismissShellResume}
      />
    )}
    {bar?.kind === "elsewhere" && rect && visible && exited && (
      <SessionNoticeBar
        rect={rect}
        tone="amber"
        message={i18n.t("otherInstanceTab")}
      />
    )}
    {bar?.kind === "previous" && rect && visible && exited && (
      <SessionNoticeBar
        rect={rect}
        tone="amber"
        message={
          previousError
            ? i18n.t("previousVersionEndFailed", { error: previousError })
            : i18n.t("previousVersionTab")
        }
        actionLabel={onEndPrevious ? i18n.t("previousVersionEnd") : undefined}
        onAction={onEndPrevious}
      />
    )}
    {bar?.kind === "reopen" && rect && visible && exited && (
      <SessionNoticeBar
        rect={rect}
        tone="cyan"
        message={i18n.t("shellEndedNotice")}
        actionLabel={i18n.t("shellReopen")}
        onAction={onReopenShell}
      />
    )}
    {exitedNotice && rect && visible && exited && (
      <SessionNoticeBar
        rect={rect}
        tone={exitedNotice.tone}
        message={i18n.t(exitedNotice.messageKey, exitedNotice.messageParams)}
        actionLabel={
          exitedNotice.showResumeAction && onResumeAgent
            ? i18n.t("agentResume")
            : undefined
        }
        onAction={exitedNotice.showResumeAction ? onResumeAgent : undefined}
        dismissLabel={i18n.t(
          exitedNotice.tone === "red" ? "authAlertDismiss" : "agentResumeIgnore",
        )}
        // A faixa mesclada dispensa as DUAS fontes de uma vez -- deixar só
        // uma sairia e a outra reapareceria sozinha no próximo render com
        // conteúdo diferente, parecendo que "dispensar" não funcionou.
        // Chamar o handler que não tem nada pra dispensar é um no-op seguro
        // (`withoutAuthAlert`/dismissedResumeInvites já tratam isso).
        onDismiss={() => {
          onDismissAuthAlert?.();
          onDismissResume?.();
        }}
      />
    )}
    {authAlert && rect && visible && !exited && (
      <SessionNoticeBar
        rect={rect}
        tone="red"
        message={i18n.t(authAlertMessageKey(authAlert.kind, "runtime"))}
        dismissLabel={
          onDismissAuthAlert ? i18n.t("authAlertDismiss") : undefined
        }
        onDismiss={onDismissAuthAlert}
      />
    )}
    {approvalRequest && rect && visible && !exited && (
      <ApprovalPanel
        key={approvalRequest.id}
        request={approvalRequest}
        rect={rect}
        focused={focused}
      />
    )}
    {connection && (
      <CanoStatus
        rect={rect}
        visible={visible}
        connection={connection}
        failure={connectionFailure}
        knownHostsCommand={knownHostsCommand ?? null}
        onRetry={onReconnect}
        onEditHost={onEditHost}
        host={remoteHost}
        agentWait={remoteAgentWait}
        install={remoteInstall}
        onOpenSettings={onOpenSettings}
      />
    )}
    <ContextMenu
      onOpenChange={(o) => {
        if (!o) return;
        const term = termRef.current;
        setMenuHasSelection(term?.hasSelection() ?? false);
        setMenuMouseMode(
          (term?.modes.mouseTrackingMode ?? "none") !== "none",
        );
        setMenuLink(hoveredLinkRef.current);
      }}
    >
      <ContextMenuTrigger asChild disabled={!visible}>
        <div
          ref={containerRef}
          // Sem contorno próprio: quem emoldura é o PAINEL (ver `App`). A borda
          // aqui só cercava a caixa do terminal, que em modo prompt é meia
          // altura — o painel focado aparecia com moldura na metade de baixo.
          className={`overflow-hidden bg-transparent ${fullBleed ? "" : "rounded-[4px] px-2.5"}`}
          style={
            visible && zoom !== undefined
              ? {
                  ...nodeZoomStyle(zoom),
                  ...nodeLiveClip(hidden),
                  // O nó Terminal do Orbit também tem a lista por cima.
                  ...(covered ? { opacity: 0 } : {}),
                }
              : visible && rect
              ? {
                  paddingTop: fullBleed ? 0 : LIVE_PAD_TOP_PX,
                  paddingBottom: fullBleed ? 0 : LIVE_PAD_BOTTOM_PX,
                  position: "absolute",
                  left: fullBleed
                    ? `${rect.left}%`
                    : `calc(${rect.left}% + ${LIVE_INSET_X_PX}px)`,
                  top: `${rect.top}%`,
                  width: fullBleed
                    ? `${rect.width}%`
                    : `calc(${rect.width}% - ${LIVE_INSET_X_PX * 2}px)`,
                  height: `${rect.height}%`,
                  // Recorte da faixa ao vivo. `height` acima é o tamanho que o
                  // `fit` mede e que vira `resizeSession` — ele NÃO entra nesta
                  // conta. O que se move aqui é só a posição: `top` empurra o
                  // terminal para que o topo dele encoste no fim da lista de
                  // blocos, e `clipPath` corta embaixo o que sobrou. Nenhum dos
                  // dois muda o TAMANHO, que é o que o `ResizeObserver` observa
                  // — por isso o PTY não sabe que algo mudou.
                  ...liveClip,
                  ...(covered ? { opacity: 0 } : {}),
                }
              : { display: "none" }
          }
        />
      </ContextMenuTrigger>
      <ContextMenuContent>
        {menuLink && (
          <>
            <ContextMenuItem
              onSelect={() =>
                void writeClipboardText(menuLink).catch(() => {})
              }
            >
              {i18n.t("copyLink")}
            </ContextMenuItem>
            <ContextMenuSeparator />
          </>
        )}
        {menuMouseMode && !menuHasSelection ? (
          <ContextMenuItem disabled>
            {i18n.t(IS_MAC ? "selectionHintMac" : "selectionHintOther")}
          </ContextMenuItem>
        ) : (
          <>
            <ContextMenuItem
              disabled={!menuHasSelection}
              onSelect={() => copySelection(false)}
            >
              {i18n.t("copySelection")}
            </ContextMenuItem>
            <ContextMenuItem
              disabled={!menuHasSelection}
              onSelect={() => copySelection(true)}
            >
              {i18n.t("copyAsMarkdown")}
            </ContextMenuItem>
          </>
        )}
        <ContextMenuItem onSelect={pasteFromMenu}>
          {i18n.t("pasteClipboard")}
        </ContextMenuItem>
        <ContextMenuSeparator />
        <ContextMenuItem onSelect={() => onSearch?.()}>
          {i18n.t("searchTerminal")}
        </ContextMenuItem>
        <ContextMenuSeparator />
        {paneMenu && (
          <>
            <ContextMenuItem
              disabled={!paneMenu.canZoom}
              onSelect={paneMenu.onZoom}
            >
              {paneMenu.zoomed ? <CornersIn size={15} /> : <CornersOut size={15} />}
              {i18n.t(paneMenu.zoomed ? "paneRestore" : "paneMaximize")}
              <ContextMenuShortcut>{paneMenu.zoomCombo}</ContextMenuShortcut>
            </ContextMenuItem>
            <ContextMenuItem
              disabled={!paneMenu.canSwap}
              onSelect={paneMenu.onSwap}
            >
              <ArrowsLeftRight size={15} />
              {i18n.t("paneSwapNeighbor")}
              <ContextMenuShortcut>{paneMenu.swapHint}</ContextMenuShortcut>
            </ContextMenuItem>
            <ContextMenuSub>
              <ContextMenuSubTrigger disabled={!paneMenu.canMove}>
                <CaretDoubleRight size={15} />
                {i18n.t("paneMoveToTab")}
              </ContextMenuSubTrigger>
              <ContextMenuSubContent>
                {paneMenu.tabs.map((tab) => (
                  <ContextMenuItem
                    key={tab.id}
                    onSelect={() => paneMenu.onMoveToTab(tab.id)}
                  >
                    <TerminalGlyph size={15} />
                    {tab.label}
                  </ContextMenuItem>
                ))}
                {paneMenu.tabs.length > 0 && <ContextMenuSeparator />}
                <ContextMenuItem
                  disabled={!paneMenu.canNewTab}
                  onSelect={() => paneMenu.onMoveToTab(null)}
                >
                  <Plus size={15} />
                  {i18n.t("paneMoveNewTab")}
                </ContextMenuItem>
              </ContextMenuSubContent>
            </ContextMenuSub>
            <ContextMenuSeparator />
          </>
        )}
        <ContextMenuItem onSelect={() => onSplit?.("v")}>
          {i18n.t("splitRight")}
        </ContextMenuItem>
        <ContextMenuItem onSelect={() => onSplit?.("h")}>
          {i18n.t("splitDown")}
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
    {linkTip && visible && (
      <div
        role="tooltip"
        className="pointer-events-none fixed z-50 max-w-[420px] rounded-[4px] border border-tyba-border-strong bg-tyba-overlay px-2.5 py-1 text-xs text-tyba-text shadow-lg"
        style={{ left: linkTip.x + 12, top: linkTip.y + 18 }}
      >
        <div>{i18n.t(IS_MAC ? "openLinkHintMac" : "openLinkHintOther")}</div>
        <div className="truncate font-mono text-[11px] text-tyba-text-muted">
          {parsePathUri(linkTip.uri)?.path ?? linkTip.uri}
        </div>
      </div>
    )}
    </>
  );
}
