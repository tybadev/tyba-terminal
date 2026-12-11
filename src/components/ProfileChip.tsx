import type { ProfileColor } from "../lib/accountProfile";
import { profileFill } from "../lib/accountProfileView";

/**
 * A etiqueta do perfil do quadro Perfis (`.pchip`): ponto da cor e o nome,
 * pílula com o fundo e o contorno inteiros na cor do perfil (nunca barra de um
 * lado só). `sm` é a da lateral, do caminho do pane e do ⌘T.
 */
export function ProfileChip({
  name,
  color,
  small = false,
}: {
  name: string;
  color: ProfileColor;
  small?: boolean;
}) {
  const fill = profileFill(color);
  return (
    <span
      className={`inline-flex shrink-0 items-center rounded-full font-sans whitespace-nowrap text-tyba-text ${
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
      {name}
    </span>
  );
}

/** O ponto da cor do perfil na aba (quadro P4, `.pdot`). */
export function ProfileDot({ name, color }: { name: string; color: ProfileColor }) {
  return (
    <span
      role="img"
      aria-label={name}
      title={name}
      className="block size-[7px] shrink-0 rounded-full"
      style={{ background: profileFill(color) }}
    />
  );
}
