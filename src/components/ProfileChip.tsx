import { PushPin } from "@phosphor-icons/react";

import type { ProfileColor } from "../lib/accountProfile";
import { profileFill } from "../lib/accountProfileView";

/** A cor da etiqueta: a do perfil, ou a neutra (`null`: o "Padrão"). */
const fillOf = (color: ProfileColor | null) => (color ? profileFill(color) : "var(--tyba-text-faint)");

/**
 * A etiqueta do perfil do quadro Perfis (`.pchip`): ponto da cor e o nome,
 * pílula com o fundo e o contorno inteiros na cor do perfil (nunca barra de um
 * lado só). `sm` é a da lateral, do caminho do pane e do ⌘T. `pinned`: a
 * sessão fixada nele, com o PushPin na cor do perfil (quadro PerfilNaSessao);
 * `color` nulo é a etiqueta neutra do "Padrão".
 */
export function ProfileChip({
  name,
  color,
  small = false,
  pinned = false,
  truncate = false,
}: {
  name: string;
  color: ProfileColor | null;
  small?: boolean;
  pinned?: boolean;
  /** A etiqueta encolhe e corta o nome, em vez de empurrar a linha. */
  truncate?: boolean;
}) {
  const fill = fillOf(color);
  return (
    <span
      className={`inline-flex ${truncate ? "min-w-0" : "shrink-0"} items-center rounded-full font-sans whitespace-nowrap text-tyba-text ${
        small ? "h-[17px] gap-1 px-1.5 text-[10.5px] font-medium" : "h-[22px] gap-1.5 px-2 text-[12px] font-semibold"
      }`}
      style={{
        background: `color-mix(in srgb, ${fill} 12%, transparent)`,
        boxShadow: `inset 0 0 0 1px color-mix(in srgb, ${fill} 35%, transparent)`,
      }}
    >
      <i
        aria-hidden
        className={`block shrink-0 rounded-full ${small ? "size-[5px]" : "size-[7px]"}`}
        style={{ background: fill }}
      />
      {truncate ? <span className="truncate">{name}</span> : name}
      {pinned && (
        <PushPin
          aria-hidden
          size={small ? 9 : 11}
          weight="bold"
          // Tamanho na classe: o item do ⌘T (cmdk) força 16px em todo svg sem `size-`.
          className={`ml-px shrink-0 ${small ? "size-[9px]" : "size-[11px]"}`}
          style={{ color: fill }}
        />
      )}
    </span>
  );
}

/** O ponto da cor do perfil na aba (quadro P4, `.pdot`). Fixado: um anel em
 *  volta de um ponto menor (quadro PerfilNaSessao, prancha 8); `color` nulo é
 *  o perfil removido, cinza. `hollow`: o contorno vazio (`.pdot.hollow`) da
 *  aba sem perfil, que só mostra onde o perfil se troca. */
export function ProfileDot({
  name,
  color,
  ring = false,
  hollow = false,
}: {
  name: string;
  color: ProfileColor | null;
  ring?: boolean;
  hollow?: boolean;
}) {
  const fill = fillOf(color);
  if (hollow) {
    return (
      <span
        role="img"
        aria-label={name}
        title={name}
        className="block size-[7px] shrink-0 rounded-full"
        style={{ boxShadow: `inset 0 0 0 1.5px ${fillOf(null)}` }}
      />
    );
  }
  return (
    <span
      role="img"
      aria-label={name}
      title={name}
      className={`block shrink-0 rounded-full ${ring ? "mx-[3px] size-[5px]" : "size-[7px]"}`}
      style={ring ? { background: fill, outline: `1.5px solid ${fill}`, outlineOffset: "1.5px" } : { background: fill }}
    />
  );
}
