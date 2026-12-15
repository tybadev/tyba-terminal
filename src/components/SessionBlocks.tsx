import { memo, useCallback, useMemo } from "react";

import {
  ActiveBlockHeader,
  blocksRect,
  liveRect,
  padSlackPx,
} from "./ActiveBlock";
import { BLOCK_GAP_PX, BlockList, type SnippetInviteAction } from "./BlockList";
import { SshTypedNote, type SshNoteAction } from "./SshTypedNote";
import { RemoteDaemonNote } from "./RemoteDaemonNote";
import type { DaemonNoteAction } from "../lib/remoteDaemon";
import { LIVE_PAD_Y_PX } from "./TerminalView";
import type { PaneId, SessionId } from "../lib/ipc";
import type { SessionBlocksData } from "../lib/sessionBlocks";

interface Props extends SessionBlocksData {
  /**
   * Devolve o comando para a linha DESTE painel. Recebe a sessão para que o
   * texto nunca dependa de qual painel está ativo quando chega.
   */
  onInject: (sessionId: SessionId, text: string) => void;
  /**
   * O `focusPane` do core, cru.
   *
   * Cru de propósito: um `() => focusPane(pane)` montado pelo `App` dentro do
   * `map` nasce com identidade nova a cada render e derruba o `memo` deste
   * componente. Quem amarra o painel é o `useCallback` aqui dentro, onde a
   * dependência é um `PaneId` — comparável por valor.
   */
  onFocusPane: (pane: PaneId) => Promise<void>;
  onPick: (id: number, event: React.MouseEvent) => void;
  onClearPick: () => void;
  onHeaderPx: (id: SessionId, px: number) => void;
  /** Resposta ao aviso do `ssh` digitado; a sessão vai junto, como no `onInject`. */
  onSshNote: (sessionId: SessionId, action: SshNoteAction) => void;
  /** Resposta ao cartão do daemon remoto; a sessão vai junto, como no `onInject`. */
  onDaemonNote: (sessionId: SessionId, action: DaemonNoteAction) => void;
  /** "Salvar como snippet" pelo bloco; a sessão vai junto, como no `onInject`. */
  onSaveSnippet: (sessionId: SessionId, command: string) => void;
  /** Resposta ao convite de snippet; a sessão vai junto, como no `onInject`. */
  onSnippetInvite: (
    sessionId: SessionId,
    action: SnippetInviteAction,
    command: string,
  ) => void;
}

/**
 * O painel de blocos de uma sessão: a lista e o header do comando em execução sobre
 * a faixa ao vivo.
 *
 * Existe para dar uma FRONTEIRA de memoização por sessão. O `App` é um
 * componente só e re-renderiza a ~60 Hz enquanto um comando escreve; sem esta
 * fronteira, o corpo deste painel era montado inline dentro de um `map` e todo
 * `rect`, `opened` e `onActivate` nascia de novo em cada quadro — o `memo` da
 * `BlockList` comparava props sempre diferentes e nunca curto-circuitava, em
 * TODO painel, inclusive nos que nada tinham a ver com o comando rodando.
 *
 * > [!warning] As props têm de continuar sendo primitivos e referências
 * > estáveis. Objeto ou arrow montados no JSX do `App` recolocam o defeito, e
 * > ele não aparece na tela: compila, roda e só custa quadro. Ver
 * > `lib/sessionBlocks` e o teste dele.
 */
export const SessionBlocks = memo(function SessionBlocks({
  sessionId,
  paneId,
  left,
  top,
  width,
  height,
  blocks,
  live,
  used,
  headerPx,
  fontSizePx,
  lineHeightPx,
  cellWidthPx,
  openedCwd,
  openedAtMs,
  openedProfileName,
  openedProfileColor,
  active,
  command,
  commandStartedAtMs,
  runningNote,
  marked,
  copyCombo,
  sshNote,
  sshNoteAlias,
  swapMark,
  daemonNote,
  daemonNoteAlias,
  daemonNoteUser,
  snippetInvite,
  onInject,
  onFocusPane,
  onPick,
  onClearPick,
  onHeaderPx,
  onSshNote,
  onDaemonNote,
  onSaveSnippet,
  onSnippetInvite,
}: Props) {
  const pane = useMemo(
    () => ({ left, top, width, height }),
    [left, top, width, height],
  );
  const listRect = useMemo(
    () => blocksRect(pane, live, used),
    [pane, live, used],
  );
  const liveBox = useMemo(() => liveRect(pane, used), [pane, used]);
  // A saída sobe além do que a conta em % diz, porque o recorte desconta o
  // padding do terminal. Lista e header acompanham pelo mesmo tanto.
  const lift = padSlackPx(LIVE_PAD_Y_PX, used);
  const opened = useMemo(
    () => ({
      cwd: openedCwd,
      atMs: openedAtMs,
      profile:
        openedProfileName && openedProfileColor
          ? { name: openedProfileName, color: openedProfileColor }
          : null,
    }),
    [openedCwd, openedAtMs, openedProfileName, openedProfileColor],
  );
  const activate = useCallback(() => {
    void onFocusPane(paneId);
  }, [onFocusPane, paneId]);
  const inject = useCallback(
    (text: string) => onInject(sessionId, text),
    [onInject, sessionId],
  );
  const saveSnippet = useCallback(
    (command: string) => onSaveSnippet(sessionId, command),
    [onSaveSnippet, sessionId],
  );
  const answerInvite = useCallback(
    (action: SnippetInviteAction, command: string) =>
      onSnippetInvite(sessionId, action, command),
    [onSnippetInvite, sessionId],
  );
  const answerSshNote = useCallback(
    (action: SshNoteAction) => onSshNote(sessionId, action),
    [onSshNote, sessionId],
  );
  // Elemento memoizado: a `BlockList` é `memo` e o recebe como prop.
  const daemonCard = useMemo(
    () =>
      daemonNote && daemonNoteAlias ? (
        <RemoteDaemonNote
          note={daemonNote}
          alias={daemonNoteAlias}
          user={daemonNoteUser}
          onAction={(action) => onDaemonNote(sessionId, action)}
        />
      ) : null,
    [daemonNote, daemonNoteAlias, daemonNoteUser, onDaemonNote, sessionId],
  );
  const reportHeaderPx = useCallback(
    (px: number) => onHeaderPx(sessionId, px),
    [onHeaderPx, sessionId],
  );

  return (
    <>
      {/* Sem `blocks.length > 0`: a lista é o que COBRE o terminal, e o
          terminal em modo prompt é meia altura do painel. Escondida enquanto
          não houvesse bloco, o painel recém-aberto mostrava a caixa do xterm no
          rodapé e vazio em cima — o "abre já menor" do split. Vazia ela é um
          scroller com o cartão-zero dentro. */}
      <BlockList
        blocks={blocks}
        rect={listRect}
        bottomInset={live ? headerPx + lift + BLOCK_GAP_PX : 0}
        fontSizePx={fontSizePx}
        lineHeightPx={lineHeightPx}
        cellWidthPx={cellWidthPx}
        opened={opened}
        swapMark={swapMark}
        tail={daemonCard}
        onInject={active ? inject : undefined}
        onSaveSnippet={active ? saveSnippet : undefined}
        // Some quando o próximo comando começa (notas do quadro A).
        invite={live ? null : snippetInvite}
        onInvite={answerInvite}
        onActivate={active ? undefined : activate}
        marked={marked}
        onPick={onPick}
        onClearPick={onClearPick}
        copyCombo={copyCombo}
      />
      {live && (
        <ActiveBlockHeader
          command={command}
          startedAtMs={commandStartedAtMs}
          note={runningNote}
          rect={liveBox}
          liftPx={lift}
          paneTop={pane.top}
          onHeight={reportHeaderPx}
          below={
            sshNote && (
              <SshTypedNote note={sshNote} alias={sshNoteAlias} onAction={answerSshNote} />
            )
          }
        />
      )}
    </>
  );
});
