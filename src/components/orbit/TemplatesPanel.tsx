import { useLayoutEffect, useRef, useState, type CSSProperties } from "react";
import { Trans, useTranslation } from "react-i18next";
import {
  Browser,
  Cube,
  DotsSixVertical,
  LockSimple,
  NotePencil,
  Plus,
  PlugsConnected,
  Stack,
  Terminal,
  TerminalWindow,
  Trash,
  Warning,
  X,
} from "@phosphor-icons/react";

import { AgentIcon } from "@/components/icons/AgentIcon";
import { ClaudeIcon } from "@/components/icons/ClaudeIcon";
import { OpenAIIcon } from "@/components/icons/OpenAIIcon";
import { Button } from "@/components/ui/button";
import { Kbd } from "@/components/ui/kbd";
import { LINE_B } from "@/components/plate";
import type { NodeKind, OrbitEdge, OrbitNode } from "@/lib/orbit";
import {
  MAX_TEMPLATE_NAME_CHARS,
  TEMPLATE_DRAG_TYPE,
  baseName,
  dirOutsideNode,
  previewLayout,
  templateDirs,
  templateServices,
  templateVariables,
  type AppliedVariables,
  type Template,
} from "@/lib/orbitTemplate";
import { ConfirmDelete } from "./ConfirmDelete";
import { DRAWER_WIDE, LINE_R } from "./drawer";
import { EDGE_COLOR } from "./nodes/NodeFrame";

/** O ícone de cada nó, na cor do tipo (o mesmo do card no canvas). */
export function MoldMark({ kind, size = 11 }: { kind: NodeKind; size?: number }) {
  switch (kind.type) {
    case "agent":
      return kind.runner === "claude" ? (
        <ClaudeIcon size={size} className="text-tyba-amber" />
      ) : kind.runner === "codex" ? (
        <OpenAIIcon size={size} className="text-tyba-cyan" />
      ) : (
        <AgentIcon size={size} className="text-tyba-text" />
      );
    case "process":
      return <TerminalWindow size={size} weight="bold" className="text-tyba-text-muted" />;
    case "terminal":
      return <Terminal size={size} weight="bold" className="text-tyba-green" />;
    case "note":
      return <NotePencil size={size} weight="bold" className="text-tyba-violet" />;
    case "integration":
      return <PlugsConnected size={size} weight="bold" className="text-tyba-violet" />;
    case "service":
      return <Cube size={size} weight="bold" className="text-tyba-blue" />;
    case "browser":
      return <Browser size={size} weight="bold" className="text-tyba-cyan" />;
  }
}

/** Um ícone por nó, na cor do tipo (a prévia mínima do item da biblioteca). */
function Types({ nodes }: { nodes: readonly OrbitNode[] }) {
  return (
    <span className="ml-auto inline-flex gap-[3px]">
      {nodes.map((n) => (
        <span key={n.id} className="flex">
          <MoldMark kind={n.kind} />
        </span>
      ))}
    </span>
  );
}

const PREVIEW_H = 132;
const CHIP_H = 22;
const PAD = 14;

/**
 * A prévia do molde em canvas pequeno (quadro M1/M2): cada nó vira uma
 * peça com o ícone e o título no canto dele, e as ligações por baixo.
 */
function MoldPreview({ nodes, edges }: { nodes: readonly OrbitNode[]; edges: readonly OrbitEdge[] }) {
  const box = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    setWidth(el.clientWidth);
    const ro = new ResizeObserver(() => setWidth(el.clientWidth));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const layout = previewLayout(nodes, edges);
  // A peça mais larga cabe à direita: o canto vai até 70% da largura.
  const px = (fx: number) => PAD + fx * Math.max(0, width * 0.7 - PAD);
  const py = (fy: number) => PAD + fy * (PREVIEW_H - 2 * PAD - CHIP_H);
  const anchor = (id: string) => {
    const n = layout.nodes.find((m) => m.id === id);
    return n ? { x: px(n.x) + 18, y: py(n.y) + CHIP_H / 2 } : null;
  };
  return (
    <div
      ref={box}
      className="relative shrink-0 overflow-hidden rounded-[8px] border border-tyba-border-strong bg-tyba-sunken"
      style={{
        height: PREVIEW_H,
        backgroundImage:
          "radial-gradient(circle, color-mix(in srgb, var(--tyba-text) 14%, transparent) 1px, transparent 1.4px)",
        backgroundSize: "14px 14px",
      }}
    >
      {width > 0 && (
        <>
          <svg aria-hidden className="absolute inset-0 size-full">
            {edges.map((e) => {
              const a = anchor(e.from);
              const b = anchor(e.to);
              if (!a || !b) return null;
              const mx = (a.x + b.x) / 2;
              const my = (a.y + b.y) / 2;
              const vertical = Math.abs(b.y - a.y) > Math.abs(b.x - a.x);
              const d = vertical
                ? `M${a.x} ${a.y} C ${a.x} ${my}, ${b.x} ${my}, ${b.x} ${b.y}`
                : `M${a.x} ${a.y} C ${mx} ${a.y}, ${mx} ${b.y}, ${b.x} ${b.y}`;
              return (
                <path
                  key={e.id}
                  d={d}
                  fill="none"
                  strokeWidth={1.3}
                  stroke={`color-mix(in srgb, ${EDGE_COLOR[e.kind]} 70%, transparent)`}
                />
              );
            })}
          </svg>
          {layout.nodes.map((n) => (
            <span
              key={n.id}
              className="absolute flex max-w-[45%] items-center gap-[5px] rounded-[5px] bg-[var(--tyba-glass-piece)] px-[7px] text-[10.5px] whitespace-nowrap text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-strong)]"
              style={{ left: px(n.x), top: py(n.y), height: CHIP_H }}
            >
              <span className="flex shrink-0">
                <MoldMark kind={n.kind} />
              </span>
              <span className="truncate">{n.title || n.id}</span>
            </span>
          ))}
        </>
      )}
    </div>
  );
}

/** Erro do formulário (quadro M4): aviso vermelho de contorno inteiro. */
function FormError({ message, hint }: { message: string; hint: string | null }) {
  return (
    <div
      role="alert"
      className="grid shrink-0 grid-cols-[auto_1fr] items-start gap-2 rounded-[6px] border border-tyba-red/50 bg-tyba-red-tint px-2.5 py-2 text-[11.5px] leading-[17px] text-tyba-red"
    >
      <Warning size={14} className="mt-px" />
      <span>
        {message}
        {hint && <span className="block text-tyba-text-muted">{hint}</span>}
      </span>
    </div>
  );
}

const label = "text-[11px] text-tyba-text-faint";
const field =
  "w-full rounded-[6px] border border-tyba-border-strong bg-tyba-sunken px-2.5 py-[6px] font-mono text-[12px] text-tyba-text outline-none";
const levaKey = "pt-1 text-[10px] tracking-[0.08em] text-tyba-text-faint uppercase";
const chip =
  "inline-flex h-[22px] items-center gap-[5px] rounded-[5px] px-2 font-mono text-[11px] whitespace-nowrap text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-field)]";
const ghostBtn =
  "inline-flex items-center gap-[7px] rounded-[6px] px-2.5 py-[7px] text-[12px] whitespace-nowrap text-tyba-text-muted hover:text-tyba-text";
const outlineBtn =
  "inline-flex items-center gap-[7px] rounded-[6px] border border-tyba-border-strong px-3 py-[7px] text-[12px] whitespace-nowrap text-tyba-text hover:border-tyba-text-muted";

/** A seleção do canvas para o formulário de molde novo (só a prévia). */
export interface MoldSelection {
  nodes: OrbitNode[];
  edges: OrbitEdge[];
  /** Ligações com uma ponta fora: caem do molde. */
  dropped: OrbitEdge[];
  /** Título de um nó do grafo (a ponta de fora da ligação que cai). */
  titleOf: (id: string) => string;
}

/** O erro do core e o que ele valia: some quando a seleção ou o nome mudam. */
interface SaveError {
  message: string;
  key: string;
}

/**
 * Gaveta Moldes (quadro MoldesOrbit), a quarta da faixa: a biblioteca desta
 * máquina à esquerda, à direita o molde aberto (M2), o formulário de molde
 * novo (M1) ou o vazio (V). Arrastar um item para o canvas aplica onde
 * soltar (quem recebe o soltar é a tela). Montar, renomear, apagar e aplicar
 * é do core.
 */
export function TemplatesPanel({
  templates,
  graphDir,
  selection,
  creating,
  onCreating,
  onSave,
  onRename,
  onDelete,
  onApplyCenter,
  onDragTemplate,
  onClose,
}: {
  templates: readonly Template[];
  graphDir: string;
  selection: MoldSelection;
  /** O formulário de molde novo está aberto. */
  creating: boolean;
  onCreating: (creating: boolean) => void;
  /** Grava o pendente e chama o core; o erro volta como exceção. */
  onSave: (name: string) => Promise<Template>;
  onRename: (id: string, name: string) => Promise<void>;
  onDelete: (id: string) => Promise<void>;
  onApplyCenter: (template: Template) => void;
  onDragTemplate: (template: Template | null) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [openId, setOpenId] = useState<string | null>(null);
  const open = templates.find((x) => x.id === openId) ?? templates[0] ?? null;
  const [newName, setNewName] = useState("");
  const [rename, setRename] = useState<{ id: string; name: string } | null>(null);
  const [error, setError] = useState<SaveError | null>(null);
  const [busy, setBusy] = useState(false);
  const [askDelete, setAskDelete] = useState(false);

  const selKey = selection.nodes.map((n) => n.id).join(",");
  const newKey = `${newName.trim()}\n${selKey}`;
  const shownError = error && error.key === newKey && creating ? error : null;
  const hasSelection = selection.nodes.length > 0;
  const nodesText = (count: number) => t("orbitMoldNodes", { count });

  const select = (tpl: Template) => {
    setOpenId(tpl.id);
    setRename(null);
    setError(null);
    onCreating(false);
  };

  const save = async () => {
    if (busy || !hasSelection || newName.trim() === "" || shownError) return;
    setBusy(true);
    try {
      const tpl = await onSave(newName);
      setOpenId(tpl.id);
      setNewName("");
      setError(null);
      onCreating(false);
    } catch (e) {
      setError({ message: String(e), key: newKey });
    } finally {
      setBusy(false);
    }
  };

  const renameName = rename && open && rename.id === open.id ? rename.name : (open?.name ?? "");
  const renameKey = `${open?.id}\n${renameName.trim()}`;
  const renameError = error && !creating && error.key === renameKey ? error : null;
  const dirty = !!open && renameName.trim() !== open.name;
  const saveRename = async () => {
    if (!open || !dirty || busy || renameName.trim() === "" || renameError) return;
    setBusy(true);
    try {
      await onRename(open.id, renameName);
      setRename(null);
      setError(null);
    } catch (e) {
      setError({ message: String(e), key: renameKey });
    } finally {
      setBusy(false);
    }
  };

  const item =
    "relative flex flex-col gap-[5px] rounded-[7px] border border-transparent py-2 pr-2.5 pl-6 text-left text-[12px] leading-4 text-tyba-text hover:bg-tyba-raised aria-[current=true]:bg-[var(--tyba-glass-active)] aria-[current=true]:bg-[image:var(--tyba-pill-sheen)] aria-[current=true]:shadow-[var(--tyba-pill-on)]";
  const meta = "flex items-center gap-1.5 text-[10.5px] text-tyba-text-faint";
  const levaRow = "grid grid-cols-[84px_1fr] items-start gap-2.5";

  const dropped = selection.dropped;
  const droppedLine =
    dropped.length === 1 ? (
      <Trans
        i18nKey="orbitMoldDropped"
        count={1}
        values={{
          kind: t(`orbitEdge_${dropped[0].kind}`),
          node: selection.titleOf(
            selection.nodes.some((n) => n.id === dropped[0].from) ? dropped[0].to : dropped[0].from,
          ),
        }}
        components={{ m: <span className="font-mono" /> }}
      />
    ) : dropped.length > 1 ? (
      t("orbitMoldDropped", { count: dropped.length })
    ) : null;

  const newForm = (
    <form
      aria-label={t("orbitCtxSaveMold")}
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
      className="flex min-w-0 flex-1 flex-col gap-3.5 overflow-y-auto px-[18px] py-4"
    >
      <div className="flex flex-col gap-1.5">
        <label className={label} htmlFor="orbit-mold-name">
          {t("orbitMoldNameNew", { max: MAX_TEMPLATE_NAME_CHARS })}
        </label>
        <input
          id="orbit-mold-name"
          autoFocus
          spellCheck={false}
          autoCorrect="off"
          autoCapitalize="off"
          value={newName}
          onChange={(e) => setNewName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              // Esc fecha o formulário sem gravar; a gaveta fica.
              e.stopPropagation();
              onCreating(false);
            }
          }}
          className={`${field} focus:border-tyba-green/50`}
        />
      </div>
      {shownError && (
        <FormError
          message={shownError.message}
          hint={(() => {
            const node = dirOutsideNode(shownError.message);
            return node ? t("orbitMoldDirOutsideHint", { node, dir: baseName(graphDir) }) : null;
          })()}
        />
      )}
      <div className="flex flex-col gap-1.5">
        <span className={label}>
          {selection.edges.length > 0
            ? t("orbitMoldSelectionEdges", {
                count: selection.edges.length,
                nodes: nodesText(selection.nodes.length),
              })
            : t("orbitMoldSelection", { nodes: nodesText(selection.nodes.length) })}
        </span>
        <MoldPreview nodes={selection.nodes} edges={selection.edges} />
        {droppedLine && <span className="text-[10.5px] text-tyba-text-faint">{droppedLine}</span>}
      </div>
      <div className="flex flex-col gap-2 text-[11.5px] text-tyba-text-muted">
        <div className={levaRow}>
          <span className={levaKey}>{t("orbitMoldLevaDirs")}</span>
          <span className="leading-[17px]">
            <Trans
              i18nKey="orbitMoldRuleDirs"
              values={{ dir: baseName(graphDir) }}
              components={{ m: <span className="font-mono" /> }}
            />
          </span>
        </div>
        <div className={levaRow}>
          <span className={levaKey}>{t("orbitMoldLevaVars")}</span>
          <span className="leading-[17px]">
            <Trans
              i18nKey="orbitMoldRuleVars"
              values={{ example: "{{nome}}" }}
              components={{ m: <span className="font-mono" /> }}
            />
          </span>
        </div>
      </div>
      <div className="mt-auto flex items-center gap-2 pt-1">
        <button type="button" onClick={() => onCreating(false)} className={ghostBtn}>
          {t("orbitMoldCancel")}
        </button>
        <span className="flex-1" />
        <Button
          type="submit"
          size="sm"
          disabled={busy || !hasSelection || newName.trim() === "" || !!shownError}
        >
          <Stack size={13} />
          {t("orbitMoldSave")}
          <Kbd>↵</Kbd>
        </Button>
      </div>
    </form>
  );

  const moldForm = open && (
    <form
      key={open.id}
      aria-label={open.name}
      onSubmit={(e) => {
        e.preventDefault();
        void saveRename();
      }}
      className="flex min-w-0 flex-1 flex-col gap-3.5 overflow-y-auto px-[18px] py-4"
    >
      <div className="flex flex-col gap-1.5">
        <label className={label} htmlFor="orbit-mold-rename">
          {t("orbitMoldNameSaved")}
        </label>
        <input
          id="orbit-mold-rename"
          spellCheck={false}
          autoCorrect="off"
          autoCapitalize="off"
          value={renameName}
          onChange={(e) => setRename({ id: open.id, name: e.target.value })}
          className={`${field} focus:border-tyba-text-faint`}
        />
      </div>
      {renameError && <FormError message={renameError.message} hint={null} />}
      <div className="flex flex-col gap-1.5">
        <span className={label}>
          {t("orbitMoldPreview", {
            nodes: nodesText(open.nodes.length),
            edges: t("orbitMoldEdges", { count: open.edges.length }),
          })}
        </span>
        <MoldPreview nodes={open.nodes} edges={open.edges} />
      </div>
      <Leva template={open} levaRow={levaRow} />
      <div className="mt-auto flex items-center gap-2 pt-1">
        <button type="button" onClick={() => setAskDelete(true)} className={`${ghostBtn} hover:text-tyba-red`}>
          <Trash size={12} />
          {t("orbitMoldDelete")}
        </button>
        <span className="flex-1" />
        <button type="button" onClick={() => onApplyCenter(open)} className={outlineBtn}>
          <Plus size={12} />
          {t("orbitMoldApplyCenter")}
        </button>
        <Button
          type="submit"
          size="sm"
          disabled={!dirty || busy || renameName.trim() === "" || !!renameError}
        >
          {t("orbitMoldRename")}
        </Button>
      </div>
    </form>
  );

  const empty = (
    <div className="flex flex-1 flex-col items-center justify-center gap-2.5 px-10 py-6 text-center text-[12px] leading-[18px] text-tyba-text-faint">
      <span className="flex size-11 items-center justify-center rounded-[10px] bg-tyba-text/[.05] text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border-field)]">
        <Stack size={22} />
      </span>
      <b className="text-[13px] font-medium text-tyba-text">{t("orbitMoldEmptyTitle")}</b>
      <span>
        <Trans
          i18nKey="orbitMoldEmptyBody"
          components={{
            b: <span className="text-tyba-text" />,
          }}
        />
        <br />
        {t("orbitMoldEmptyBody2")}
      </span>
    </div>
  );

  return (
    <aside
      id="orbit-molds"
      data-orbit-sheet
      role="dialog"
      aria-labelledby="orbit-molds-title"
      onKeyDown={(e) => {
        if (e.key === "Escape") onClose();
      }}
      className={`${DRAWER_WIDE} font-mono`}
    >
      <div className={`flex h-14 shrink-0 items-center gap-3 pr-2.5 pl-5 ${LINE_B}`}>
        <span className="flex size-6 shrink-0 items-center justify-center rounded-[6px] bg-tyba-cyan/15 text-tyba-cyan">
          <Stack size={14} weight="bold" />
        </span>
        <span className="flex min-w-0 flex-1 flex-col">
          <span id="orbit-molds-title" className="text-[13.5px] font-medium text-tyba-text">
            {t("orbitMolds")}
          </span>
          <span className="truncate text-[11px] text-tyba-text-faint">{t("orbitMoldsSubtitle")}</span>
        </span>
        <button
          type="button"
          aria-label={t("orbitMoldsClose")}
          onClick={onClose}
          className="rounded-[5px] p-1.5 text-tyba-text-faint hover:bg-tyba-raised hover:text-tyba-text"
        >
          <X size={14} />
        </button>
      </div>
      <div className="flex min-h-0 flex-1">
        <nav
          aria-label={t("orbitMoldsList")}
          className={`flex w-44 shrink-0 flex-col gap-[3px] overflow-y-auto px-2 py-3 ${LINE_R}`}
        >
          <span className="px-2.5 pb-1 text-[10px] tracking-[0.08em] text-tyba-text-faint uppercase">
            {t("orbitIntLibrary")}
          </span>
          {templates.length === 0 && !creating && (
            <span className="px-2.5 py-1.5 text-[11.5px] text-tyba-text-faint">{t("orbitMoldsNone")}</span>
          )}
          {templates.map((tpl) => (
            <button
              key={tpl.id}
              type="button"
              draggable
              aria-current={!creating && open?.id === tpl.id}
              onClick={() => select(tpl)}
              onDragStart={(e) => {
                e.dataTransfer.setData(TEMPLATE_DRAG_TYPE, tpl.id);
                e.dataTransfer.effectAllowed = "copy";
                // A pegada tracejada do molde segue o ponteiro (a tela desenha).
                const blank = new Image();
                blank.src = "data:image/gif;base64,R0lGODlhAQABAAAAACH5BAEKAAEALAAAAAABAAEAAAICTAEAOw==";
                e.dataTransfer.setDragImage(blank, 0, 0);
                onDragTemplate(tpl);
              }}
              onDragEnd={() => onDragTemplate(null)}
              className={`${item} cursor-grab active:cursor-grabbing`}
            >
              <DotsSixVertical size={12} className="absolute top-2.5 left-[7px] text-tyba-text-ghost" />
              <span className="truncate">{tpl.name}</span>
              <span className={meta}>
                {nodesText(tpl.nodes.length)}
                <Types nodes={tpl.nodes} />
              </span>
            </button>
          ))}
          {creating && (
            <button
              type="button"
              aria-current
              className="flex flex-col gap-[5px] rounded-[7px] border border-tyba-green/45 px-2.5 py-2 text-left text-[12px] leading-4 text-tyba-text"
            >
              <span className="truncate">{newName.trim() || "…"}</span>
              <span className={meta}>
                {t("orbitMoldNew", { nodes: nodesText(selection.nodes.length) })}
                <Types nodes={selection.nodes} />
              </span>
            </button>
          )}
          <button
            type="button"
            disabled={!hasSelection}
            onClick={() => {
              setError(null);
              onCreating(true);
            }}
            className="flex items-center gap-2 rounded-[7px] px-2.5 py-2 text-left text-[12px] text-tyba-text-muted enabled:hover:bg-tyba-raised enabled:hover:text-tyba-text disabled:opacity-45"
          >
            <Plus size={12} />
            {t("orbitMoldSaveSelection")}
          </button>
          <span className="flex-1" />
          {templates.length > 0 && (
            <div className="flex flex-col gap-1 px-2.5 text-[10.5px] leading-[15px]">
              <span className="text-tyba-cyan">{t("orbitMoldDragTitle")}</span>
              <span className="text-tyba-text-faint">{t("orbitMoldDragBody")}</span>
            </div>
          )}
        </nav>
        {creating ? newForm : (moldForm ?? empty)}
      </div>
      {askDelete && open && (
        <ConfirmDelete
          title={t("orbitMoldDeleteTitle", { name: open.name })}
          body={t("orbitMoldDeleteBody")}
          onConfirm={async () => {
            await onDelete(open.id);
            setOpenId(null);
          }}
          onClose={() => setAskDelete(false)}
        />
      )}
    </aside>
  );
}

/** O que o molde leva (M2): variáveis, pastas relativas e o aviso do Serviço. */
function Leva({ template, levaRow }: { template: Template; levaRow: string }) {
  const { t } = useTranslation();
  const vars = templateVariables(template);
  const dirs = templateDirs(template);
  const services = templateServices(template);
  if (vars.length === 0 && dirs.length === 0 && services.length === 0) return null;
  return (
    <div className="flex flex-col gap-2 text-[11.5px] text-tyba-text-muted">
      {vars.length > 0 && (
        <div className={levaRow}>
          <span className={levaKey}>{t("orbitMoldLevaVars")}</span>
          <span className="flex flex-wrap items-center gap-1.5">
            {vars.map((v) => (
              <span key={v.name} className={chip}>
                {v.secret && <LockSimple size={11} className="text-tyba-amber" />}
                {v.name}
                {v.secret && (
                  <small className="font-sans text-[10.5px] text-tyba-text-faint">
                    {t("orbitMoldSecretOnlyName")}
                  </small>
                )}
              </span>
            ))}
          </span>
        </div>
      )}
      {dirs.length > 0 && (
        <div className={levaRow}>
          <span className={levaKey}>{t("orbitMoldLevaDirs")}</span>
          <span className="flex flex-wrap items-center gap-1.5">
            {dirs.map((d) => (
              <span key={d.dir} className={chip}>
                {d.dir}
                <small className="font-sans text-[10.5px] text-tyba-text-faint">
                  {d.titles.join(", ")}
                </small>
              </span>
            ))}
          </span>
        </div>
      )}
      {services.length > 0 && (
        <div className={levaRow}>
          <span className={levaKey}>{t("orbitMoldLevaService")}</span>
          <span className="leading-[17px]">
            {t("orbitMoldServiceNote", { names: services.join(", ") })}
          </span>
        </div>
      )}
    </div>
  );
}

/**
 * A pegada do molde arrastado da gaveta (quadro M3 (2)): contorno tracejado
 * inteiro do tamanho dele no zoom de agora, centrado no ponteiro, com as
 * peças dos nós e "solte para aplicar".
 */
export function TemplateGhost({
  template,
  at,
  zoom,
}: {
  template: Template;
  /** O ponteiro, em px dentro da área do canvas. */
  at: { x: number; y: number };
  zoom: number;
}) {
  const { t } = useTranslation();
  const xs = template.nodes.map((n) => n.position.x);
  const ys = template.nodes.map((n) => n.position.y);
  const minX = Math.min(...xs);
  const minY = Math.min(...ys);
  const w = Math.max(...template.nodes.map((n) => n.position.x + n.size.w)) - minX;
  const h = Math.max(...template.nodes.map((n) => n.position.y + n.size.h)) - minY;
  const style: CSSProperties = {
    left: at.x - (w * zoom) / 2,
    top: at.y - (h * zoom) / 2,
    width: w * zoom,
    height: h * zoom,
  };
  return (
    <div
      aria-hidden
      className="pointer-events-none absolute z-[9] rounded-[12px] border-[1.5px] border-dashed border-tyba-green/70 bg-tyba-green-fill/[.06] font-mono"
      style={style}
    >
      {template.nodes.map((n) => (
        <span
          key={n.id}
          className="absolute flex h-[30px] items-center gap-1.5 rounded-[8px] bg-[var(--tyba-glass-piece)] px-[9px] text-[11.5px] whitespace-nowrap text-tyba-text-muted opacity-80 [box-shadow:var(--tyba-lens)]"
          style={{ left: (n.position.x - minX) * zoom + 14, top: (n.position.y - minY) * zoom + 14 }}
        >
          <MoldMark kind={n.kind} size={12} />
          {n.title || n.id}
        </span>
      ))}
      <span className="absolute top-[calc(100%+8px)] left-0 inline-flex items-center gap-1.5 text-[11.5px] whitespace-nowrap text-tyba-green">
        <Stack size={12} />
        {t("orbitMoldDropHint", { name: template.name })}
      </span>
    </div>
  );
}

/**
 * O aviso de baixo depois de aplicar (quadro M3): o que entrou, o que mudou
 * nas variáveis (criadas, secreta sem valor em âmbar com cadeado, as que já
 * existiam), o botão Variáveis e o ⌘Z.
 */
export function AppliedNotice({
  applied,
  mod,
  onVariables,
  onUndo,
  onClose,
}: {
  applied: { name: string; nodes: number; variables: AppliedVariables };
  mod: string;
  onVariables: () => void;
  onUndo: () => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const { created, secretEmpty, existing } = applied.variables;
  const touched = created.length + secretEmpty.length + existing.length > 0;
  const pill =
    "shrink-0 rounded-full bg-tyba-text/[.08] px-[11px] py-[3px] text-[11.5px] whitespace-nowrap text-tyba-text hover:bg-tyba-text/[.12]";
  return (
    <div
      role="status"
      className="absolute bottom-[84px] left-1/2 z-20 flex max-w-[calc(100%-48px)] -translate-x-1/2 items-start gap-3 rounded-[6px] border border-tyba-border-strong bg-tyba-surface py-[9px] pr-2.5 pl-3.5 text-[12px] leading-[18px] text-tyba-text-muted shadow-[var(--tyba-shadow-md)]"
    >
      <span className="flex min-w-0 flex-col gap-0.5">
        <span className="truncate">
          <Trans
            i18nKey="orbitMoldApplied"
            values={{
              name: applied.name,
              nodes: t("orbitMoldAppliedNodes", { count: applied.nodes }),
            }}
            components={{ b: <b className="font-medium text-tyba-text" /> }}
          />
        </span>
        {(created.length > 0 || secretEmpty.length > 0) && (
          <span className="truncate">
            {created.length > 0 && (
              <>
                {t("orbitMoldAppliedCreated")}{" "}
                <span className="font-mono text-tyba-text">{created.join(", ")}</span>
              </>
            )}
            {created.length > 0 && secretEmpty.length > 0 && " · "}
            {secretEmpty.length > 0 && (
              <>
                {t("orbitMoldAppliedSecret", { count: secretEmpty.length })}{" "}
                <span className="font-mono text-tyba-amber">
                  <LockSimple size={11} className="inline align-[-1px]" /> {secretEmpty.join(", ")}
                </span>
              </>
            )}
          </span>
        )}
        {existing.length > 0 && (
          <span className="truncate text-tyba-text-faint">
            {t("orbitMoldAppliedExisting", { count: existing.length, names: existing.join(", ") })}
          </span>
        )}
      </span>
      {touched && (
        <button type="button" onClick={onVariables} className={pill}>
          {t("orbitMoldAppliedVars")}
        </button>
      )}
      <button type="button" onClick={onUndo} className={pill}>
        {t("orbitMoldUndo", { mod })}
      </button>
      <button
        type="button"
        aria-label={t("close")}
        onClick={onClose}
        className="flex shrink-0 p-[3px] text-tyba-text-faint hover:text-tyba-text"
      >
        <X size={12} />
      </button>
    </div>
  );
}
