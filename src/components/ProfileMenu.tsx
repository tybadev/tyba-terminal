import type { ComponentType, ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Check, Folder, GearSix, PushPin } from "@phosphor-icons/react";

import type { ProfileRef } from "../lib/accountProfile";
import { profileFill } from "../lib/accountProfileView";
import { checkedChoice, type SessionProfileView } from "../lib/profileMode";
import { ProfileChip } from "./ProfileChip";

/** As peças do menu onde os itens moram: o `DropdownMenu` (popover do ponto,
 *  seletor do ⌘T) ou o `ContextMenu` (submenu da aba). Os dois têm o mesmo
 *  item e o mesmo fio. */
export interface MenuParts {
  Item: ComponentType<{ onSelect?: (e: Event) => void; className?: string; children?: ReactNode }>;
  Separator: ComponentType<{ className?: string }>;
}

/** O ponto de cada perfil no menu (`.pmenu .mi .pdot`): 7px com 3px de lado.
 *  `null`: o Padrão, vazado. */
function MenuDot({ profile }: { profile: ProfileRef | null }) {
  return (
    <span
      aria-hidden
      className="mx-[3px] block size-[7px] shrink-0 rounded-full"
      style={
        profile
          ? { background: profileFill(profile.color) }
          : { boxShadow: "inset 0 0 0 1.5px var(--tyba-text-faint)" }
      }
    />
  );
}

const CHECK = <Check size={14} weight="bold" className="shrink-0 text-tyba-text" />;

/**
 * O perfil da sessão (quadro PerfilNaSessao, pranchas 4-6): cabeçalho com o
 * estado, Automático "pela pasta", os perfis, Padrão (sem perfil), a dica e
 * "Gerenciar perfis…". No seletor do ⌘T (`compact`) só as escolhas.
 * Só pinta e devolve a escolha: quem decide o que acontece é o core.
 */
export function ProfileMenu({
  parts: { Item, Separator },
  view,
  profiles,
  onPick,
  onManage,
  compact = false,
}: {
  parts: MenuParts;
  view: SessionProfileView;
  profiles: readonly ProfileRef[];
  /** "auto", o id de um perfil, ou "none" (Padrão). */
  onPick: (choice: string) => void;
  onManage?: () => void;
  compact?: boolean;
}) {
  const { t } = useTranslation();
  const checked = checkedChoice(view);
  return (
    <>
      {!compact && (
        <div className="flex items-center gap-1.5 whitespace-nowrap px-2 py-1.5 text-[11px] font-medium text-tyba-text-faint">
          {view.kind === "auto" ? (
            <>
              <Folder size={12} className="shrink-0" />
              {t("profileMenuAutoNow")}
              {view.profile ? (
                <ProfileChip name={view.profile.name} color={view.profile.color} small />
              ) : (
                <span>{t("profileNone")}</span>
              )}
            </>
          ) : (
            <>
              <PushPin size={12} className="shrink-0" />
              {view.kind === "gone" ? (
                t("profileRemovedUsingDefault")
              ) : (
                <>
                  {t("profileMenuPinnedIn")}
                  {view.kind === "pinned" ? (
                    <ProfileChip name={view.profile.name} color={view.profile.color} small />
                  ) : (
                    <ProfileChip name={t("profileDefault")} color={null} small />
                  )}
                </>
              )}
            </>
          )}
        </div>
      )}
      <Item onSelect={() => onPick("auto")}>
        <Folder size={14} />
        {t("profileAuto")}
        <span className="ml-auto inline-flex items-center gap-2 font-mono text-[10.5px] text-tyba-text-faint">
          {t("profileByFolder")}
          {checked === "auto" && CHECK}
        </span>
      </Item>
      <Separator />
      {profiles.map((p) => (
        <Item key={p.id} onSelect={() => onPick(p.id)}>
          <MenuDot profile={p} />
          <span className="min-w-0 truncate">{p.name}</span>
          {checked === p.id && <span className="ml-auto flex">{CHECK}</span>}
        </Item>
      ))}
      <Item onSelect={() => onPick("none")}>
        <MenuDot profile={null} />
        {t("profileDefaultNone")}
        {checked === "none" && <span className="ml-auto flex">{CHECK}</span>}
      </Item>
      {!compact && (
        <>
          <Separator />
          <div className="max-w-[260px] px-2 pt-0.5 pb-1.5 text-[11px] leading-4 text-tyba-text-faint">
            {t("profileMenuHint")}
          </div>
          {onManage && (
            <Item onSelect={onManage}>
              <GearSix size={14} />
              {t("profileManage")}
            </Item>
          )}
        </>
      )}
    </>
  );
}
