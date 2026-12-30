import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowClockwise,
  ArrowUpRight,
  Check,
  Clock,
  Copy,
  Devices,
  DotsThree,
  FileX,
  Info,
  Key,
  Laptop,
  LinkBreak,
  PencilSimple,
  Prohibit,
  ShieldCheck,
  SignIn,
  SignOut,
  Trash,
  WarningCircle,
  X,
} from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";
import {
  onTailnetDevices,
  onTailnetHere,
  onTailnetState,
  tailnetDevices,
  tailnetHere,
  tailnetLabel,
  tailnetLogout,
  tailnetResetPairings,
  tailnetRevoke,
  tailnetSetLabel,
  tailnetStart,
  tailnetStatus,
  tailnetStop,
  type TailnetAccess,
  type TailnetDevice,
  type TailnetHere,
  type TailnetStatus,
} from "../../lib/ipc";
import { openExternalUrl, writeClipboardText } from "../../lib/clipboard";
import { translateError } from "../../lib/errors";
import {
  LABEL_MAX,
  MAX_DEVICES,
  accessesThis,
  connectedDevices,
  daysUntil,
  deviceName,
  deviceState,
  labelLength,
  revokedSessions,
  failureReason,
  nodeFailureKey,
  pairingsBroken,
  pairingsResettable,
  splitLoginUrl,
  switchOn,
  tailnetCard,
} from "../../lib/tailnet";
import { SettingButton, SettingGroup, SettingLine, SettingStatus } from "./rows";
import { TailnetPairDialog } from "./TailnetPair";

const COORDINATOR = "login.tailscale.com";

/** O selo "Experimental" ao lado do título (quadro `.chip.exp`). */
function ExperimentalChip() {
  const { t } = useTranslation();
  return (
    <span className="ml-2 inline-flex h-5 items-center rounded-[5px] px-2 align-[2px] text-[11px] font-medium text-tyba-amber shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-amber-fill)_45%,transparent)]">
      {t("tailnetExperimental")}
    </span>
  );
}

/**
 * Para que lado vai o acesso, daqui (quadro ParearAparelho22, Q4a: `.chip.acc`
 * embaixo do estado). Azul quando o aparelho tem acesso a este computador.
 */
const ACCESS: Record<TailnetAccess, { icon: React.ElementType; label: string; reaches: boolean }> = {
  incoming: { icon: SignIn, label: "tailnetAccessIncoming", reaches: true },
  outgoing: { icon: SignOut, label: "tailnetAccessOutgoing", reaches: false },
  both: { icon: Devices, label: "tailnetAccessBoth", reaches: true },
};

function AccessChip({ access }: { access: TailnetAccess }) {
  const { t } = useTranslation();
  const { icon: Icon, label, reaches } = ACCESS[access];
  return (
    <span
      className={`inline-flex h-5 items-center gap-[5px] rounded-[5px] px-2 text-[11px] whitespace-nowrap ${
        reaches
          ? "text-tyba-blue shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-blue)_40%,transparent)]"
          : "text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border-field)]"
      }`}
    >
      <Icon size={12} />
      {t(label)}
    </span>
  );
}

/** Nota com ícone (quadro `.snote`). */
function Note({ icon: Icon, children }: { icon: React.ElementType; children: React.ReactNode }) {
  return (
    <div className="flex items-start gap-2 py-2.5 text-[12.5px] leading-[18px] text-tyba-text-faint">
      <Icon size={14} className="mt-px shrink-0" />
      <span>{children}</span>
    </div>
  );
}

/** Caixa de erro com contorno inteiro (quadro `.errline`), nunca barra de um lado. */
function ErrLine({
  tone,
  icon: Icon,
  title,
  children,
  acts,
}: {
  tone: "red" | "amber";
  icon: React.ElementType;
  title: string;
  children: React.ReactNode;
  acts?: React.ReactNode;
}) {
  const box =
    tone === "red"
      ? "shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-red-fill)_55%,transparent)] bg-[color-mix(in_srgb,var(--tyba-red-fill)_6%,transparent)]"
      : "shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-amber-fill)_55%,transparent)] bg-[color-mix(in_srgb,var(--tyba-amber-fill)_7%,transparent)]";
  return (
    <div
      role="alert"
      className={`grid grid-cols-[auto_minmax(0,1fr)] gap-x-2.5 gap-y-1 rounded-[10px] px-3.5 py-3 text-[12.5px] leading-[18px] text-tyba-text-muted ${box}`}
    >
      <span className={`flex ${tone === "red" ? "text-tyba-red" : "text-tyba-amber"}`}>
        <Icon size={16} />
      </span>
      <div>
        <div className="font-semibold text-tyba-text">{title}</div>
        {children}
      </div>
      {acts && <div className="col-start-2 mt-1.5 flex flex-wrap items-center gap-2">{acts}</div>}
    </div>
  );
}

/** Diálogo de confirmação no desenho do quadro (`.dlg` + `ul.what`). */
function ConfirmDialog({
  icon: Icon,
  title,
  body,
  items,
  confirm,
  busy,
  onCancel,
  onConfirm,
}: {
  icon: React.ElementType;
  title: string;
  body: React.ReactNode;
  items: { icon: React.ElementType; text: React.ReactNode }[];
  confirm: string;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open onOpenChange={(open) => !open && onCancel()}>
      <DialogContent
        role="alertdialog"
        showCloseButton={false}
        className={`grid w-[480px] max-w-[480px] gap-2.5 rounded-[14px] px-[22px] pt-[22px] pb-[18px] ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`}
      >
        <DialogTitle className="m-0 flex items-center gap-2.5 text-[16px] leading-[22px] font-bold">
          <span className="grid size-[30px] shrink-0 place-items-center rounded-[9px] bg-[color-mix(in_srgb,var(--tyba-red-fill)_14%,transparent)] text-tyba-red">
            <Icon size={16} />
          </span>
          {title}
        </DialogTitle>
        <DialogDescription asChild>
          <div className="grid gap-2.5 text-[13px] leading-5 text-tyba-text-muted">
            <p className="m-0">{body}</p>
            {items.length > 0 && (
              <ul className="m-0 grid list-none gap-1.5 p-0 text-[12.5px] leading-[18px]">
                {items.map(({ icon: I, text }, i) => (
                  <li key={i} className="flex items-start gap-2">
                    <I size={14} className="mt-0.5 shrink-0 text-tyba-text-faint" />
                    <span>{text}</span>
                  </li>
                ))}
              </ul>
            )}
          </div>
        </DialogDescription>
        <div className="mt-2 flex justify-end gap-2">
          <Button type="button" variant="outline" size="sm" autoFocus onClick={onCancel}>
            {t("cancel")}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="destructive"
            className="border-transparent bg-tyba-red text-white shadow-none hover:bg-tyba-red/90"
            onClick={onConfirm}
            disabled={busy}
          >
            {confirm}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}

/**
 * "Revogar X?" (quadro T2c): nomeia as sessões que ele abriu aqui, que
 * fecham, e o botão diz o número. O mesmo em Configurações e em Conexões.
 */
export function TailnetRevokeDialog({
  device,
  here,
  busy,
  onCancel,
  onConfirm,
}: {
  device: TailnetDevice;
  here: TailnetHere[];
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { t } = useTranslation();
  // As que caem: as que ele abriu aqui, pelo nome (gate do T7a).
  const closing = revokedSessions(here, device.id);
  const named = closing.flatMap((h) => (h.label ? [h.label] : []));
  // Quem este só acessa não tem o que revogar aqui: sai da lista (Q4, escolha 11).
  if (!accessesThis(device)) {
    return (
      <ConfirmDialog
        icon={Trash}
        title={t("tailnetRemoveTitle", { name: deviceName(device) })}
        body={t("tailnetRemoveBody")}
        busy={busy}
        confirm={t("tailnetRemove")}
        onCancel={onCancel}
        onConfirm={onConfirm}
        items={[]}
      />
    );
  }
  return (
    <ConfirmDialog
      icon={Prohibit}
      title={t("tailnetRevokeTitle", { name: deviceName(device) })}
      body={t("tailnetRevokeBody")}
      busy={busy}
      confirm={
        closing.length > 0 ? t("tailnetRevokeConfirmSessions", { count: closing.length }) : t("tailnetRevoke")
      }
      onCancel={onCancel}
      onConfirm={onConfirm}
      items={[
        ...(device.connectedHere > 0 ? [{ icon: LinkBreak, text: t("tailnetRevokeDrops") }] : []),
        ...(closing.length > 0
          ? [
              {
                icon: X,
                text:
                  named.length === closing.length ? (
                    <>
                      {t("tailnetRevokeSessionsNamed", { count: closing.length })}{" "}
                      {named.map((n, i) => (
                        <span key={i}>
                          {i > 0 && (i === named.length - 1 ? ` ${t("tailnetAnd")} ` : ", ")}
                          <span className="font-mono text-tyba-text">{n}</span>
                        </span>
                      ))}
                      .
                    </>
                  ) : (
                    t("tailnetRevokeSessions", { count: closing.length })
                  ),
              },
            ]
          : []),
        { icon: Check, text: t("tailnetRevokeKeeps") },
        { icon: ArrowUpRight, text: t("tailnetRevokeConsole") },
      ]}
    />
  );
}

function when(ts: number | null, t: (k: string) => string): string {
  if (ts === null) return t("tailnetNeverUsed");
  const d = new Date(ts * 1000);
  const now = new Date();
  if (now.getTime() - d.getTime() < 60_000) return t("tailnetUsedNow");
  if (d.toDateString() === now.toDateString()) return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  return d.toLocaleDateString([], { day: "numeric", month: "short" });
}

/**
 * Tailscale embutido nas Integrações (quadros T1 e T2). Some sem a flag
 * `[experimental] tailnet`. Todo estado vem do core (`tailnet://*`); a tela
 * só emite intenções.
 */
export function TailnetSection() {
  const { t } = useTranslation();
  const [status, setStatus] = useState<TailnetStatus | null>(null);
  const [devices, setDevices] = useState<TailnetDevice[]>([]);
  const [listError, setListError] = useState<string | null>(null);
  const [here, setHere] = useState<TailnetHere[]>([]);
  const [label, setLabel] = useState<string | null>(null);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [dialog, setDialog] = useState<"logout" | "pair" | { revoke: TailnetDevice } | null>(null);
  const [copied, setCopied] = useState(false);

  const card = tailnetCard(status);
  const hidden = card.kind === "hidden";

  const loadDevices = useCallback(() => {
    tailnetDevices()
      .then((d) => {
        setDevices(d);
        setListError(null);
      })
      .catch((err) => setListError(failureReason(err)));
    tailnetHere()
      .then(setHere)
      .catch(() => setHere([]));
  }, []);

  useEffect(() => {
    let alive = true;
    tailnetStatus()
      .then((s) => alive && setStatus(s))
      .catch(() => alive && setStatus(null));
    const offs = [
      onTailnetState((s) => setStatus(s)),
      onTailnetDevices(loadDevices),
      onTailnetHere(() => void tailnetHere().then(setHere).catch(() => {})),
    ];
    return () => {
      alive = false;
      for (const off of offs) void off.then((f) => f());
    };
  }, [loadDevices]);

  useEffect(() => {
    if (hidden || card.kind === "off") return;
    loadDevices();
    void tailnetLabel()
      .then(setLabel)
      .catch(() => {});
  }, [hidden, card.kind, loadDevices]);

  if (hidden || !status) return null;

  const node = status.hostname ?? "";
  const selfName = label ?? node;
  const run = (p: Promise<unknown>) => {
    setBusy(true);
    setError(null);
    void p
      .catch((err) => setError(failureReason(err) ?? translateError(err, t)))
      .finally(() => setBusy(false));
  };
  const onSwitch = (on: boolean) => run(on ? tailnetStart() : tailnetStop());
  const saveLabel = () => {
    if (renaming === null) return;
    void tailnetSetLabel(renaming)
      .then((l) => {
        setLabel(l);
        setRenaming(null);
      })
      .catch((err) => setError(failureReason(err) ?? translateError(err, t)));
  };

  const connected = connectedDevices(devices);
  const me = status.node.state === "running" ? status.node.me : null;
  const days = daysUntil(me?.keyExpiry ?? null);
  // O erro vem do core como estado (também no boot com o nó parado) ou da
  // leitura da lista.
  const listCode = status.pairingsError ?? listError;
  const broken = pairingsBroken(listCode);

  const statusChip = (() => {
    switch (card.kind) {
      case "starting":
        return <SettingStatus tone="amber" hollow>{t("tailnetStarting")}</SettingStatus>;
      case "login":
        return <SettingStatus tone="amber" hollow>{t("tailnetWaitingLogin")}</SettingStatus>;
      case "approval":
        return <SettingStatus tone="amber" hollow>{t("tailnetWaitingApproval")}</SettingStatus>;
      case "expired":
        return <SettingStatus tone="amber">{t("tailnetLoginExpired")}</SettingStatus>;
      case "on":
        return <SettingStatus tone="green">{t("tailnetConnected")}</SettingStatus>;
      case "failed":
        return <SettingStatus tone="red">{t("tailnetFailed")}</SettingStatus>;
      default:
        return null;
    }
  })();

  const loginBox = (url: string | null) => {
    if (!url) {
      return <span className="text-[12.5px] text-tyba-text-muted">{t("tailnetLoginPreparing")}</span>;
    }
    const { host, rest } = splitLoginUrl(url);
    return (
      <div className="grid gap-3">
        <span className="text-[12.5px] text-tyba-text-muted">{t("tailnetLoginOpen")}</span>
        <div className="rounded-[9px] bg-[color-mix(in_srgb,var(--tyba-text)_5%,transparent)] px-3 py-2.5 font-mono text-[12px] leading-[18px] break-all text-tyba-text-muted">
          <b className="font-bold text-tyba-text">{host}</b>
          {rest}
        </div>
        <Note icon={Key}>{t("tailnetLoginSecret")}</Note>
        <div className="flex items-center gap-2">
          <Button type="button" size="sm" onClick={() => void openExternalUrl(url)}>
            <ArrowUpRight size={14} />
            {t("tailnetLoginBrowser")}
          </Button>
          <SettingButton
            icon={copied ? <Check size={14} /> : <Copy size={14} />}
            onClick={() =>
              void writeClipboardText(url).then(() => {
                setCopied(true);
                setTimeout(() => setCopied(false), 1500);
              })
            }
          >
            {copied ? t("tailnetCopied") : t("tailnetCopy")}
          </SettingButton>
          <span className="flex-1" />
          <SettingButton tone="ghost" onClick={() => onSwitch(false)} disabled={busy}>
            {t("cancel")}
          </SettingButton>
        </div>
      </div>
    );
  };

  const below = (() => {
    switch (card.kind) {
      case "login":
        return loginBox(card.url);
      case "expired":
        return (
          <ErrLine
            tone="amber"
            icon={Clock}
            title={t("tailnetExpiredTitle", { node })}
            acts={
              card.url ? (
                <Button type="button" size="sm" onClick={() => void openExternalUrl(card.url!)}>
                  <SignOut size={14} className="-scale-x-100" />
                  {t("tailnetLoginAgain")}
                </Button>
              ) : undefined
            }
          >
            {t("tailnetExpiredBody")}
          </ErrLine>
        );
      case "failed":
        return (
          <ErrLine
            tone="red"
            icon={WarningCircle}
            title={t(`${nodeFailureKey(card.reason)}Title`)}
            acts={
              <>
                <span className="font-mono text-[11px] text-tyba-text-faint">{card.reason}</span>
                <span className="flex-1" />
                <SettingButton icon={<ArrowClockwise size={14} />} onClick={() => onSwitch(true)} disabled={busy}>
                  {t("tailnetRetry")}
                </SettingButton>
              </>
            }
          >
            {t(`${nodeFailureKey(card.reason)}Body`)}
          </ErrLine>
        );
      case "on":
        return (
          <div className="grid gap-3">
            <dl className="m-0 grid grid-cols-[150px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-1.5 text-[12.5px] leading-[18px]">
              <dt className="text-tyba-text-faint">{t("tailnetThisDevice")}</dt>
              <dd className="m-0 flex min-w-0 items-center gap-2 text-tyba-text-muted">
                {renaming === null ? (
                  <>
                    <span className="font-semibold text-tyba-text">{selfName}</span>
                    <SettingButton tone="ghost" icon={<PencilSimple size={13} />} onClick={() => setRenaming(selfName)}>
                      {t("tailnetRename")}
                    </SettingButton>
                  </>
                ) : (
                  <>
                    <Input
                      autoFocus
                      value={renaming}
                      // O teto conta `char` como o core (emoji composto
                      // inteiro), não unidades UTF-16 como o `maxLength`.
                      onChange={(e) => {
                        if (labelLength(e.target.value) <= LABEL_MAX) setRenaming(e.target.value);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") saveLabel();
                        if (e.key === "Escape") setRenaming(null);
                      }}
                      aria-label={t("tailnetThisDevice")}
                      className="h-7 w-[200px]"
                    />
                    <SettingButton onClick={saveLabel}>{t("tailnetSave")}</SettingButton>
                    <SettingButton tone="ghost" onClick={() => setRenaming(null)}>
                      {t("cancel")}
                    </SettingButton>
                  </>
                )}
              </dd>
              <dt className="text-tyba-text-faint">{t("tailnetNode")}</dt>
              <dd className="m-0 truncate font-mono text-tyba-text-muted">{node}</dd>
              <dt className="text-tyba-text-faint">{t("tailnetAccount")}</dt>
              <dd className="m-0 truncate font-mono text-tyba-text-muted">{me?.login ?? "—"}</dd>
              <dt className="text-tyba-text-faint">{t("tailnetCoordinator")}</dt>
              <dd className="m-0 truncate font-mono text-tyba-text-muted">{COORDINATOR}</dd>
              <dt className="text-tyba-text-faint">{t("tailnetExpires")}</dt>
              <dd className="m-0 text-tyba-text-muted">
                {days === null ? t("tailnetExpiresNever") : t("tailnetExpiresIn", { count: days })}
              </dd>
              <dt className="text-tyba-text-faint">{t("tailnetListening")}</dt>
              <dd className="m-0 truncate text-tyba-text-muted">
                {status.serving === "listening" ? t("tailnetListeningOne") : t("tailnetListeningNo")}
                {" · "}
                {connected > 0 ? (
                  <span className="font-semibold text-tyba-blue">{t("tailnetConnectedNow", { count: connected })}</span>
                ) : (
                  t("tailnetNoneConnected")
                )}
              </dd>
            </dl>
            <div className="flex items-center gap-2">
              <span className="flex-1" />
              <SettingButton tone="danger" icon={<SignOut size={14} />} onClick={() => setDialog("logout")}>
                {t("tailnetLogout")}
              </SettingButton>
            </div>
          </div>
        );
      default:
        return undefined;
    }
  })();

  const sessionsOf = (id: string) => here.filter((h) => h.device === id).length;
  // Logout fecha as sessões que os aparelhos abriram aqui.
  const hereSessions = here.filter((h) => h.opened).length;

  return (
    <>
      <SettingGroup title={<>{t("tailnetTitle")}<ExperimentalChip /></>}>
        <SettingLine
          label={t("tailnetJoin")}
          hint={t("tailnetJoinHint")}
          below={below}
        >
          {statusChip}
          <Switch
            checked={switchOn(card)}
            disabled={busy}
            aria-label={t("tailnetJoin")}
            onCheckedChange={onSwitch}
          />
        </SettingLine>
        {card.kind === "off" && (
          <>
            <SettingLine label={t("tailnetCoordinator")} hint={t("tailnetCoordinatorHint")}>
              <span className="font-mono text-[12.5px] text-tyba-text-muted">{COORDINATOR}</span>
            </SettingLine>
            <Note icon={ShieldCheck}>{t("tailnetOffNote")}</Note>
          </>
        )}
        {error && (
          <div className="py-2 font-mono text-[11px] text-tyba-red" role="alert">
            {error}
          </div>
        )}
      </SettingGroup>

      {(card.kind === "on" || broken) && (
        <SettingGroup
          title={t("tailnetDevices")}
          note={
            broken ? undefined : (
              // Botão desligado não recebe o ponteiro: a dica fica no span.
              <span
                className="inline-flex"
                title={devices.length >= MAX_DEVICES ? t("tailnetDevicesFull") : undefined}
              >
                <SettingButton
                  icon={<Devices size={14} />}
                  disabled={devices.length >= MAX_DEVICES}
                  onClick={() => setDialog("pair")}
                >
                  {t("tailnetPairDevice")}
                </SettingButton>
              </span>
            )
          }
        >
          {broken ? (
            <div className="mt-2">
              <ErrLine
                tone="red"
                icon={FileX}
                title={t("tailnetListBrokenTitle")}
                acts={
                  <div className="grid gap-2.5">
                    <span className="font-mono text-[11px] text-tyba-text-faint">
                      {listCode} · tailnet/pairing/devices.json
                    </span>
                    {pairingsResettable(listCode) ? (
                    <div className="flex flex-wrap items-center gap-2">
                      <SettingButton
                        tone="danger"
                        icon={<ArrowClockwise size={14} />}
                        disabled={busy}
                        onClick={() => run(tailnetResetPairings().then(loadDevices))}
                      >
                        {t("tailnetListReset")}
                      </SettingButton>
                      <span className="min-w-[200px] flex-1 text-[12px] text-tyba-text-faint">
                        {t("tailnetListResetNote")}
                      </span>
                    </div>
                    ) : (
                      <span className="text-[12px] text-tyba-text-faint">{t("tailnetListFileNote")}</span>
                    )}
                  </div>
                }
              >
                {t(pairingsResettable(listCode) ? "tailnetListBrokenBody" : "tailnetListFileBody")}
              </ErrLine>
            </div>
          ) : (
            <>
              {devices.length === 0 ? (
                <Note icon={Devices}>{t("tailnetDevicesEmpty")}</Note>
              ) : (
                <table className="w-full border-collapse text-[12.5px]">
                  <thead>
                    <tr>
                      {[t("tailnetColDevice"), t("tailnetColAccount"), t("tailnetColLastUse"), t("tailnetColState"), ""].map(
                        (h, i) => (
                          <th
                            key={i}
                            className={`border-b border-[var(--tyba-line)] pr-2 pb-1.5 text-left last:pr-0 text-[11.5px] font-medium text-tyba-text-faint ${i === 0 ? "w-[180px]" : i === 2 ? "w-[110px]" : ""}`}
                          >
                            {h}
                          </th>
                        ),
                      )}
                    </tr>
                  </thead>
                  <tbody>
                    {devices.map((d) => {
                      const st = deviceState(d);
                      const sessions = sessionsOf(d.id);
                      const name = deviceName(d);
                      return (
                        <tr key={d.id} className="[&>td]:border-b [&>td]:border-[var(--tyba-border-soft)] [&:last-child>td]:border-b-0">
                          <td className="py-[9px] pr-2">
                            <span className="inline-flex items-center gap-[9px] font-semibold text-tyba-text">
                              <span
                                className={`grid size-[26px] place-items-center rounded-[8px] ${st === "connected" ? "bg-[color-mix(in_srgb,var(--tyba-primary)_14%,transparent)] text-[var(--tyba-primary)]" : "bg-[color-mix(in_srgb,var(--tyba-text)_6%,transparent)] text-tyba-text-muted"}`}
                              >
                                <Laptop size={15} />
                              </span>
                              {name}
                            </span>
                          </td>
                          <td className="py-[9px] pr-2 font-mono text-[12px] whitespace-nowrap text-tyba-text-muted">{d.login}</td>
                          <td className="py-[9px] pr-2 whitespace-nowrap text-tyba-text-muted">{when(d.lastUsedAt, t)}</td>
                          <td className="py-[9px] pr-2 whitespace-nowrap">
                            <span className="inline-flex flex-col items-start gap-[5px]">
                            {st === "connected" ? (
                              <span className="inline-flex items-center gap-[7px] text-[12.5px] font-semibold text-tyba-blue">
                                <i className="block size-2 rounded-full bg-current" aria-hidden />
                                {t("tailnetStateConnected", { count: sessions })}
                              </span>
                            ) : st === "paired" ? (
                              <SettingStatus tone="green">{t("tailnetStatePaired")}</SettingStatus>
                            ) : (
                              <SettingStatus tone="amber" hollow>
                                {t("tailnetStateRepair")}
                              </SettingStatus>
                            )}
                              <AccessChip access={d.access} />
                            </span>
                          </td>
                          <td className="py-[9px] text-right whitespace-nowrap">
                            <span className="inline-flex items-center gap-2">
                              {!accessesThis(d) ? (
                                // Só este acessa: nada a revogar aqui; "Remover" no menu da linha.
                                <>
                                  {st === "repair" && (
                                    <SettingButton onClick={() => setDialog("pair")}>{t("tailnetPairAgain")}</SettingButton>
                                  )}
                                  <DropdownMenu>
                                    <DropdownMenuTrigger asChild>
                                      <Button
                                        variant="ghost"
                                        size="icon-sm"
                                        aria-label={t("connectionsMoreActions", { alias: name })}
                                      >
                                        <DotsThree weight="bold" />
                                      </Button>
                                    </DropdownMenuTrigger>
                                    <DropdownMenuContent align="end">
                                      <DropdownMenuItem variant="destructive" onSelect={() => setDialog({ revoke: d })}>
                                        <Trash />
                                        {t("tailnetRemove")}
                                      </DropdownMenuItem>
                                    </DropdownMenuContent>
                                  </DropdownMenu>
                                </>
                              ) : st === "repair" ? (
                                <>
                                  <SettingButton onClick={() => setDialog("pair")}>{t("tailnetPairAgain")}</SettingButton>
                                  <SettingButton tone="ghost" onClick={() => setDialog({ revoke: d })}>
                                    {t("tailnetRemove")}
                                  </SettingButton>
                                </>
                              ) : (
                                <SettingButton tone="danger" onClick={() => setDialog({ revoke: d })}>
                                  {t("tailnetRevoke")}
                                </SettingButton>
                              )}
                            </span>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              )}
              <Note icon={Info}>{t("tailnetRevokeNote")}</Note>
            </>
          )}
        </SettingGroup>
      )}

      {dialog === "pair" && (
        <TailnetPairDialog selfName={selfName} node={node} onClose={() => setDialog(null)} />
      )}

      {dialog === "logout" && (
        <ConfirmDialog
          icon={SignOut}
          title={t("tailnetLogoutTitle")}
          body={t("tailnetLogoutBody", { name: selfName, node })}
          busy={busy}
          confirm={t("tailnetLogout")}
          onCancel={() => setDialog(null)}
          onConfirm={() => {
            run(tailnetLogout());
            setDialog(null);
          }}
          items={[
            ...(connected > 0
              ? [{ icon: LinkBreak, text: t("tailnetLogoutDrops", { count: connected }) }]
              : []),
            ...(hereSessions > 0 ? [{ icon: X, text: t("tailnetLogoutSessions", { count: hereSessions }) }] : []),
            ...(devices.length > 0
              ? [{ icon: Devices, text: t("tailnetLogoutRepair", { count: devices.length }) }]
              : []),
            { icon: ArrowUpRight, text: t("tailnetLogoutConsole") },
          ]}
        />
      )}

      {dialog !== null && typeof dialog === "object" && (
        <TailnetRevokeDialog
          device={dialog.revoke}
          here={here}
          busy={busy}
          onCancel={() => setDialog(null)}
          onConfirm={() => {
            const id = dialog.revoke.id;
            setDialog(null);
            run(tailnetRevoke(id).then(loadDevices));
          }}
        />
      )}
    </>
  );
}
