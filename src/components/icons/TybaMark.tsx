import mark128 from "@/assets/tyba-mark-128.png";
import mark256 from "@/assets/tyba-mark-256.png";

// O logo é a imagem aprovada pelo dono em 2026-12-12 (fonte em
// `src-tauri/icons/art/tyba-mark.png`), reduzida para 128 e 256 px. Arquivo
// importado pelo Vite como o `AppIconPicker` faz com as miniaturas: as duas
// PNGs passam do limite de inline (4 KB), então viram URL da própria origem e
// não data URI — que a CSP (`img-src` cai no `default-src 'self'`) bloquearia.

/** A marca em cor de marca: o logo com o brilho que já traz. */
export function TybaMark({ size = 16 }: { size?: number }) {
  return (
    <img
      src={mark128}
      srcSet={`${mark128} 128w, ${mark256} 256w`}
      sizes={`${size}px`}
      width={size}
      height={size}
      alt=""
      aria-hidden="true"
      draggable={false}
      className="shrink-0 select-none"
    />
  );
}

/**
 * A marca de uma cor só, na cor do texto em volta (`currentColor`).
 *
 * Versão reduzida para tamanhos pequenos: os quatro rios e o ponto, sem a
 * segunda onda de baixo, traço mais grosso — em 16px a onda dupla vira borrão.
 * Desenho da marca anterior ao logo de 2026-12-12; hoje sem uso.
 */
export function TybaMarkMono({
  size = 16,
  className,
}: {
  size?: number;
  className?: string;
}) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      fill="none"
      aria-hidden="true"
      className={className}
    >
      <g
        strokeWidth={4.5}
        strokeLinecap="round"
        stroke="currentColor"
        fill="none"
      >
        <path d="M15.3 4.5 Q32 31.6 48.7 4.5" />
        <path d="M58.1 12.3 Q36.9 29.3 58.1 46.8" />
        <path d="M5.8 12.3 Q27.1 29.3 5.8 46.8" />
        <path d="M11.8 53.6 Q32 25.8 52.2 53.6" />
      </g>
      <circle cx="32" cy="29.4" r="5" fill="currentColor" />
    </svg>
  );
}
