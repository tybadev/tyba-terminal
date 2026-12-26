import { useEffect, useReducer, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowRight,
  Check,
  CheckCircle,
  CircleNotch,
  Copy,
  Desktop,
  Devices,
  Hourglass,
  Info,
  Key,
  Laptop,
  Prohibit,
  SignIn,
  SignOut,
  Warning,
  WarningCircle,
  XCircle,
} from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";
import {
  onTailnetPairing,
  tailnetPairCancel,
  tailnetPairConfirm,
  tailnetPairDial,
  tailnetPairOpen,
  type TailnetDevice,
  type TailnetPairingEvent,
} from "../../lib/ipc";
import { writeClipboardText } from "../../lib/clipboard";
import { translateError } from "../../lib/errors";
import {
  PAIR_START,
  countdown,
  deviceName,
  failureReason,
  pairFailure,
  pairReducer,
  routePairEvent,
  sasGroups,
  type PairSide,
} from "../../lib/tailnet";

type Tone = "blue" | "green" | "amber" | "red";

const GLYPH: Record<Tone, string> = {
  blue: "text-tyba-blue bg-[color-mix(in_srgb,var(--tyba-blue)_12%,transparent)]",
  green: "text-tyba-green bg-[color-mix(in_srgb,var(--tyba-green-fill)_14%,transparent)]",
  amber: "text-tyba-amber bg-[color-mix(in_srgb,var(--tyba-amber-fill)_16%,transparent)]",
  red: "text-tyba-red bg-[color-mix(in_srgb,var(--tyba-red-fill)_14%,transparent)]",
};
// Contorno inteiro no tom (quadro `.dlg.red|amber|ok`); nunca barra de um lado.
const OUTLINE: Record<Tone, string> = {
  blue: "",
  green: "shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-green-fill)_50%,transparent)]",
  amber: "shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-amber-fill)_55%,transparent)]",
  red: "shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-red-fill)_60%,transparent)]",
};

const FAIL_ICON = {
  xCircle: XCircle,
  hourglass: Hourglass,
  warnCircle: WarningCircle,
  prohibit: Prohibit,
  warning: Warning,
} as const;

function Shell({
  tone,
  glyph,
  icon: Icon,
  title,
  right,
  children,
  acts,
  onClose,
}: {
  tone: Tone;
  glyph: Tone;
  icon: React.ElementType;
  title: React.ReactNode;
  right?: React.ReactNode;
  children: React.ReactNode;
  acts: React.ReactNode;
  onClose: () => void;
}) {
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent
        showCloseButton={false}
        className={`grid w-[440px] max-w-[440px] gap-2.5 rounded-[14px] px-[22px] pt-[22px] pb-[18px] ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC} ${OUTLINE[tone]}`}
      >
        <DialogTitle className="m-0 flex items-center gap-2.5 text-[16px] leading-[22px] font-bold">
          <span className={`grid size-[30px] shrink-0 place-items-center rounded-[9px] ${GLYPH[glyph]}`}>
            <Icon size={16} />
          </span>
          <span className="min-w-0 flex-1 truncate">{title}</span>
          {right}
        </DialogTitle>
        <DialogDescription asChild>
          <div className="grid gap-2.5 text-[13px] leading-5 text-tyba-text-muted">{children}</div>
        </DialogDescription>
        <div className="mt-2 flex items-center justify-end gap-2">{acts}</div>
      </DialogContent>
    </Dialog>
  );
}

/** O cartão de um aparelho no diálogo (quadro `.peer`). */
function Peer({ icon: Icon, name, sub }: { icon: React.ElementType; name: string; sub: string }) {
  return (
    <div className="flex items-center gap-2.5 rounded-[10px] bg-[var(--tyba-raised)] px-3 py-2.5">
      <span className="grid size-[26px] place-items-center rounded-[8px] bg-[color-mix(in_srgb,var(--tyba-text)_6%,transparent)] text-tyba-text-muted">
        <Icon size={15} />
      </span>
      <div className="min-w-0 flex-1">
        <div className="truncate text-[13px] font-semibold text-tyba-text">{name}</div>
        <div className="truncate font-mono text-[11.5px] text-tyba-text-faint">{sub}</div>
      </div>
    </div>
  );
}

function Wait({ children }: { children: React.ReactNode }) {
  return (
    <div className="flex items-center gap-2 text-[12.5px] text-tyba-text-muted">
      <CircleNotch size={14} className="animate-spin" />
      {children}
    </div>
  );
}

/** Conexões a mais recusadas na mesma janela (T3 f5), em qualquer passo. */
function RefusedNote({ codes }: { codes: string[] }) {
  const { t } = useTranslation();
  if (codes.length === 0) return null;
  return (
    <div className="flex items-start gap-2 text-[12px] leading-[18px] text-tyba-amber">
      <Warning size={14} className="mt-0.5 shrink-0" />
      <span>
        {t("tailnetPairRefusedExtra", { count: codes.length })}{" "}
        <span className="font-mono text-[11px] text-tyba-text-faint">{codes.join(" · ")}</span>
      </span>
    </div>
  );
}

/** A contagem da janela com o anel (quadro `.timer`). */
function Timer({ deadline, window }: { deadline: number; window: number }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 250);
    return () => clearInterval(id);
  }, []);
  const { text, left } = countdown(deadline, window, now);
  return (
    <span className="inline-flex h-6 items-center gap-1.5 rounded-full bg-[var(--tyba-raised)] px-[9px] font-mono text-[12px] font-normal text-tyba-text">
      <span
        aria-hidden
        className="size-3.5 rounded-full"
        style={{
          background: `conic-gradient(var(--tyba-primary) ${left * 100}%, color-mix(in srgb, var(--tyba-text) 14%, transparent) 0)`,
        }}
      />
      {text}
    </span>
  );
}

/** "Copiar" o nome do nó (quadro 2.2 `copyBtn`). */
function CopyNode({ node }: { node: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  return (
    <Button
      type="button"
      variant="outline"
      size="sm"
      onClick={() =>
        void writeClipboardText(node).then(() => {
          setCopied(true);
          setTimeout(() => setCopied(false), 1500);
        })
      }
    >
      {copied ? <Check size={13} /> : <Copy size={13} />}
      {copied ? t("tailnetCopied") : t("tailnetCopy")}
    </Button>
  );
}

/** Uma direção da pergunta (quadro 2.2 `.opt`): a linha inteira é o rádio. */
function DirectionOption({
  selected,
  icon: Icon,
  title,
  body,
  onSelect,
}: {
  selected: boolean;
  icon: React.ElementType;
  title: string;
  body: string;
  onSelect: () => void;
}) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={selected}
      onClick={onSelect}
      className={`flex w-full items-center gap-3 rounded-[12px] px-3.5 py-3 text-left text-tyba-text outline-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring ${
        selected
          ? "bg-[color-mix(in_srgb,var(--tyba-primary)_8%,transparent)] shadow-[inset_0_0_0_1.5px_var(--tyba-primary)]"
          : "bg-[var(--tyba-raised)]"
      }`}
    >
      <span
        className={`grid size-[30px] shrink-0 place-items-center rounded-[9px] ${
          selected
            ? "bg-[color-mix(in_srgb,var(--tyba-primary)_14%,transparent)] text-[var(--tyba-primary)]"
            : "bg-[color-mix(in_srgb,var(--tyba-text)_6%,transparent)] text-tyba-text-muted"
        }`}
      >
        <Icon size={16} />
      </span>
      <span className="flex min-w-0 flex-1 flex-col gap-[3px]">
        <span className="text-[13px] leading-[18px] font-semibold">{title}</span>
        <span className="text-[12px] leading-[17px] text-tyba-text-muted">{body}</span>
      </span>
      <span
        aria-hidden
        className={`size-4 shrink-0 rounded-full ${
          selected
            ? "bg-[var(--tyba-primary)] shadow-[inset_0_0_0_1.5px_var(--tyba-primary),inset_0_0_0_4.5px_var(--tyba-glass-float)]"
            : "shadow-[inset_0_0_0_1.5px_var(--tyba-border-field)]"
        }`}
      />
    </button>
  );
}

/**
 * O pareamento (quadros T3a–T3f e 2.2 "Parear aparelho"). Sem `side`, o
 * diálogo único pergunta a direção primeiro (2.2 Q2), igual em Conexões e em
 * Configurações. `respond`: este aparelho abre a janela de 2 min.
 * `initiate`: este aparelho pede a outro, pelo nome do nó. O core decide
 * tudo; aqui só se desenha o passo.
 */
export function TailnetPairDialog({
  side: initialSide,
  selfName,
  node,
  host: initialHost = "",
  onOpenSession,
  onClose,
}: {
  /** Já escolhida (o "Parear" de um cartão); sem ela, a pergunta vem antes. */
  side?: PairSide;
  /** O nome deste aparelho (rótulo ou nó). */
  selfName: string;
  /** O nó deste aparelho no tailnet. */
  node: string | null;
  /** `initiate`: o nó do outro lado já preenchido (o "Parear" de um cartão). */
  host?: string;
  /** Fim de quem acessa: "Abrir sessão" no aparelho recém-pareado. */
  onOpenSession?: (device: TailnetDevice) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [side, setSide] = useState<PairSide | null>(initialSide ?? null);
  const [choice, setChoice] = useState<PairSide | null>(null);
  // O ouvinte lê a direção daqui: escolher "deixar acessar" abre a janela no
  // mesmo clique, antes de um efeito novo conseguir se inscrever.
  const sideRef = useRef(side);
  sideRef.current = side;
  const [state, dispatch] = useReducer(pairReducer, PAIR_START);
  const [host, setHost] = useState(initialHost);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // Eventos que chegam antes de o `invoke` devolver o `attempt` (o
  // `waiting` da janela nova chega antes do id, inclusive na segunda).
  const early = useRef<TailnetPairingEvent[]>([]);
  const opening = useRef(false);
  const live = useRef(state);
  live.current = state;

  useEffect(() => {
    const off = onTailnetPairing((event) => {
      const route = routePairEvent(opening.current, live.current.attempt, event, sideRef.current);
      if (route === "buffer") early.current.push(event);
      if (route === "apply") dispatch({ type: "event", event, now: Date.now() });
    });
    return () => void off.then((f) => f());
  }, []);

  // Fechar a tela de qualquer jeito (desmontar) cancela a tentativa no core.
  useEffect(
    () => () => {
      const s = live.current;
      if (s.attempt !== null && s.step !== "paired" && s.step !== "failed") {
        void tailnetPairCancel(s.attempt).catch(() => {});
      }
    },
    [],
  );

  const begin = async (as: PairSide | null = side) => {
    if (as === null) return;
    setError(null);
    setBusy(true);
    early.current = [];
    opening.current = true;
    try {
      const attempt = as === "respond" ? await tailnetPairOpen() : await tailnetPairDial(host.trim());
      dispatch({ type: "begin", attempt });
      // O ref já vale a tentativa nova antes do próximo render.
      live.current = { ...PAIR_START, attempt, step: "waiting" };
      opening.current = false;
      for (const event of early.current.splice(0)) {
        if (event.attempt === attempt) dispatch({ type: "event", event, now: Date.now() });
      }
    } catch (err) {
      setError(failureReason(err) ?? translateError(err, t));
    } finally {
      opening.current = false;
      setBusy(false);
    }
  };

  const ended = state.step === "paired" || state.step === "failed";
  const cancel = () => {
    if (state.attempt !== null && !ended && state.step !== "start") {
      // O core manda `failed: cancelled`; a tela mostra "Você cancelou".
      void tailnetPairCancel(state.attempt).catch(() => {});
      return;
    }
    onClose();
  };
  const close = () => {
    if (state.attempt !== null && !ended) void tailnetPairCancel(state.attempt).catch(() => {});
    onClose();
  };
  const confirm = () => {
    if (state.attempt === null) return;
    void tailnetPairConfirm(state.attempt)
      .then(() => dispatch({ type: "confirmed" }))
      .catch((err) => setError(failureReason(err) ?? translateError(err, t)));
  };
  // Quem serve abre outra janela direto (f1–f5); quem pede volta ao nome.
  const restart = () => {
    setError(null);
    dispatch({ type: "reset" });
    if (side === "respond") {
      void begin();
      return;
    }
  };

  // O nome que o dono deu lá (T7b) antes do do nó; o do nó fica embaixo.
  const peerName =
    state.peerLabel ?? state.peerName ?? (side === "initiate" ? host.trim() : t("tailnetPairPeerFallback"));
  const cancelBtn = (
    <Button type="button" variant="outline" size="sm" onClick={cancel}>
      {t("cancel")}
    </Button>
  );
  const timer =
    side === "respond" && state.deadline !== null && state.window !== null ? (
      <Timer deadline={state.deadline} window={state.window} />
    ) : undefined;

  // 2.2 Q2: a direção primeiro, nada marcado; o nó deste aparelho à vista.
  if (side === null) {
    const go = () => {
      if (choice === null) return;
      sideRef.current = choice;
      setSide(choice);
      // "Deixar acessar" abre a janela de 2 min direto (Q3a).
      if (choice === "respond") void begin("respond");
    };
    return (
      <Shell
        tone="blue"
        glyph="blue"
        icon={Devices}
        title={t("tailnetPairDevice")}
        onClose={close}
        acts={
          <>
            {cancelBtn}
            <Button type="button" size="sm" onClick={go} disabled={choice === null}>
              {t("tailnetPairContinue")}
            </Button>
          </>
        }
      >
        <p className="m-0">{t("tailnetPairAsk")}</p>
        <div role="radiogroup" aria-label={t("tailnetPairAsk")} className="grid gap-2">
          <DirectionOption
            selected={choice === "initiate"}
            icon={SignOut}
            title={t("tailnetPairOut")}
            body={t("tailnetPairOutBody", { name: selfName })}
            onSelect={() => setChoice("initiate")}
          />
          <DirectionOption
            selected={choice === "respond"}
            icon={SignIn}
            title={t("tailnetPairIn")}
            body={t("tailnetPairInBody")}
            onSelect={() => setChoice("respond")}
          />
        </div>
        {node && (
          <div className="flex h-10 items-center gap-2 rounded-[10px] bg-[color-mix(in_srgb,var(--tyba-text)_5%,transparent)] pr-1.5 pl-3 text-[12px] text-tyba-text-faint">
            <Desktop size={14} className="shrink-0" />
            <span>{t("tailnetPairThisDevice")}</span>
            <span className="truncate font-mono font-semibold text-tyba-text">{node}</span>
            <span className="flex-1" />
            <CopyNode node={node} />
          </div>
        )}
      </Shell>
    );
  }

  // Quem acessa: o nome do nó de lá (Q3a, direita).
  if (state.step === "start" && side === "initiate") {
    const target = host.trim();
    return (
      <Shell
        tone="blue"
        glyph="blue"
        icon={SignOut}
        title={t("tailnetPairOut")}
        onClose={close}
        acts={
          <>
            {cancelBtn}
            <Button type="button" size="sm" onClick={() => void begin()} disabled={busy || !target}>
              {target ? t("tailnetPairDialGo", { host: target }) : t("tailnetPairDialGoEmpty")}
            </Button>
          </>
        }
      >
        <label htmlFor="tailnet-pair-host" className="text-[12px] leading-4 font-semibold text-tyba-text">
          {t("tailnetPairDialField")}
        </label>
        <Input
          id="tailnet-pair-host"
          autoFocus
          value={host}
          onChange={(e) => setHost(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && target && !busy && void begin()}
          placeholder="tyba-a1b2c3"
          spellCheck={false}
          className="font-mono"
        />
        <p className="m-0 text-[12px] leading-[17px] text-tyba-text-faint">{t("tailnetPairDialHint")}</p>
        {error && <span className="font-mono text-[11px] text-tyba-red">{error}</span>}
      </Shell>
    );
  }

  // Quem deixa acessar: a janela com o nome grande e o caminho do outro lado
  // (Q3a, esquerda). Também enquanto o core abre a janela (`start`).
  if (side === "respond" && (state.step === "start" || state.step === "waiting")) {
    return (
      <Shell
        tone="blue"
        glyph="blue"
        icon={SignIn}
        title={t("tailnetPairWaitingTitle")}
        right={timer}
        onClose={close}
        acts={
          <>
            {cancelBtn}
            {state.step === "start" && error && (
              <Button type="button" size="sm" onClick={() => void begin()} disabled={busy}>
                {t("tailnetPairTryAgain")}
              </Button>
            )}
          </>
        }
      >
        {state.step === "waiting" && <Wait>{t("tailnetPairWaitingLine")}</Wait>}
        <div className="flex items-center gap-3 rounded-[10px] bg-[var(--tyba-raised)] py-3 pr-3 pl-3.5">
          <span className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="text-[11px] leading-[14px] text-tyba-text-faint">{t("tailnetPairNodeLabel")}</span>
            <span className="truncate font-mono text-[24px] leading-[30px] font-bold tracking-[.04em] text-tyba-text">
              {node ?? selfName}
            </span>
          </span>
          {node && <CopyNode node={node} />}
        </div>
        <div className="flex items-start gap-2 text-[12.5px] leading-[18px] text-tyba-text-muted">
          <Info size={14} className="mt-0.5 shrink-0 text-tyba-text-faint" />
          <span>
            {t("tailnetPairHowTo")}{" "}
            <b className="font-semibold text-tyba-text">
              {t("tailnetPairDevice")} › {t("tailnetPairOut")}
            </b>{" "}
            › {t("tailnetPairHowToType")} <span className="font-mono text-tyba-text">{node ?? selfName}</span>
          </span>
        </div>
        <RefusedNote codes={state.refused} />
        {error && <span className="font-mono text-[11px] text-tyba-red">{error}</span>}
      </Shell>
    );
  }

  if (state.step === "waiting") {
    return (
      <Shell
        tone="blue"
        glyph="blue"
        icon={Devices}
        title={t("tailnetPairConnectingTitle", { host: host.trim() })}
        onClose={close}
        acts={cancelBtn}
      >
        <Wait>{t("tailnetPairConnectingLine")}</Wait>
        <p className="m-0 text-[12px]">{t("tailnetPairConnectingNote")}</p>
        <RefusedNote codes={state.refused} />
      </Shell>
    );
  }

  if (state.step === "sas") {
    const [a, b] = sasGroups(state.sas ?? "");
    return (
      <Shell
        tone="blue"
        glyph="blue"
        icon={Key}
        title={t("tailnetPairSasTitle")}
        right={timer}
        onClose={close}
        acts={
          <>
            {cancelBtn}
            {!state.confirmed && (
              <Button type="button" size="sm" onClick={confirm}>
                <Check size={14} />
                {t("tailnetPairConfirm")}
              </Button>
            )}
          </>
        }
      >
        <Peer
          icon={side === "respond" ? Laptop : Desktop}
          name={peerName}
          sub={[state.peerLogin, state.peerName].filter(Boolean).join(" · ")}
        />
        <div className="flex justify-center gap-[18px] pt-3.5 pb-2.5 font-mono text-[40px] leading-none font-bold tracking-[.14em] text-tyba-text">
          {a}
          <span>{b}</span>
        </div>
        {state.confirmed ? (
          <div className="flex items-center justify-center gap-2 text-[12.5px] text-tyba-text-muted">
            <span className="flex text-tyba-green">
              <Check size={14} />
            </span>
            {t("tailnetPairConfirmedWait", { peer: peerName })}
          </div>
        ) : (
          <p className="m-0 text-center text-[12px]">
            {state.peerConfirmed
              ? t("tailnetPairPeerAlreadyConfirmed", { peer: peerName })
              : t("tailnetPairSasAsk", { peer: peerName })}
          </p>
        )}
        <RefusedNote codes={state.refused} />
        {error && <span className="font-mono text-[11px] text-tyba-red">{error}</span>}
      </Shell>
    );
  }

  if (state.step === "paired") {
    const name = state.device ? deviceName(state.device) : peerName;
    return (
      <Shell
        tone="green"
        glyph="green"
        icon={CheckCircle}
        title={side === "respond" ? t("tailnetPairedServeTitle", { peer: name }) : t("tailnetPairedDialTitle", { peer: name })}
        onClose={onClose}
        acts={
          side === "initiate" && onOpenSession && state.device ? (
            <>
              <Button type="button" variant="outline" size="sm" onClick={onClose}>
                {t("close")}
              </Button>
              <Button
                type="button"
                size="sm"
                onClick={() => {
                  const device = state.device;
                  onClose();
                  if (device) onOpenSession(device);
                }}
              >
                <ArrowRight size={14} />
                {t("tailnetPairOpenSession")}
              </Button>
            </>
          ) : (
            <Button type="button" size="sm" onClick={onClose}>
              {t("tailnetPairDone")}
            </Button>
          )
        }
      >
        <p className="m-0">
          {side === "respond" ? t("tailnetPairedServeBody", { peer: name }) : t("tailnetPairedDialBody", { peer: name })}
        </p>
        <RefusedNote codes={state.refused} />
      </Shell>
    );
  }

  // failed
  const code = state.failure ?? "";
  const f = pairFailure(code, side);
  const extra = state.refused.length > 0 ? ` · ${state.refused.join(" · ")}` : "";
  return (
    <Shell
      tone={f.tone}
      glyph={f.tone}
      icon={FAIL_ICON[f.icon]}
      title={t(f.title, { peer: peerName })}
      onClose={onClose}
      acts={
        <>
          <Button type="button" variant="outline" size="sm" onClick={onClose}>
            {t("close")}
          </Button>
          <Button type="button" size="sm" onClick={restart}>
            {side === "respond" ? t("tailnetPairAnotherWindow") : t("tailnetPairTryAgain")}
          </Button>
        </>
      }
    >
      <p className="m-0">{t(f.body, { peer: peerName })}</p>
      <span className="font-mono text-[11px] text-tyba-text-faint">
        {code}
        {extra}
      </span>
    </Shell>
  );
}
