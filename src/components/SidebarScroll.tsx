import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";

import { filete, temAntes, temDepois } from "../lib/tabScroll";

/**
 * Lista da lateral que rola sem barra (quadro RolagemLateral22).
 *
 * A barra global de 8px ocupava largura da lista, encostava nos cartões e
 * ficava sempre à mostra. Aqui quem diz a posição é o filete, na vertical, e
 * só com o ponteiro sobre a lista (dono, 2026-12-24); parada, nada aceso. Cada
 * ponta só esmaece quando há item escondido nela, então o primeiro cartão não
 * some seco debaixo do título e o último fica nítido no fim.
 */
export function SidebarScroll({
  as: Tag = "div",
  className = "",
  scrollClassName = "",
  fileteClassName = "right-1",
  showFilete = true,
  children,
}: {
  as?: "div" | "nav";
  /** Caixa de fora: o lugar da lista no layout da lateral. */
  className?: string;
  /** Caixa que rola: o layout do conteúdo. */
  scrollClassName?: string;
  /** Onde o filete encosta na horizontal. */
  fileteClassName?: string;
  /** No trilho fechado (56px) o filete desalinharia os pontos. */
  showFilete?: boolean;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDivElement | null>(null);
  const [borda, setBorda] = useState({ antes: false, depois: false });
  const [marca, setMarca] = useState({ topo: 0, altura: 100 });
  const [dentro, setDentro] = useState(false);

  const medir = useCallback(() => {
    const el = ref.current;
    if (!el) return;
    // A conta da faixa de abas serve igual: é a mesma geometria noutro eixo.
    const faixa = {
      scrollLeft: el.scrollTop,
      clientWidth: el.clientHeight,
      scrollWidth: el.scrollHeight,
    };
    const antes = temAntes(faixa);
    const depois = temDepois(faixa);
    setBorda((prev) => (prev.antes === antes && prev.depois === depois ? prev : { antes, depois }));
    const next = filete(faixa);
    setMarca((prev) =>
      prev.topo === next.esquerda && prev.altura === next.largura
        ? prev
        : { topo: next.esquerda, altura: next.largura },
    );
  }, []);
  // O conteúdo muda sem a lista rolar nem mudar de tamanho: um agente entra,
  // um grupo recolhe. Medir a cada render são três leituras de layout.
  useLayoutEffect(medir);

  // A lateral muda de altura sem ninguém rolar: a janela, a alça entre as
  // duas listas.
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const observador = new ResizeObserver(medir);
    observador.observe(el);
    return () => observador.disconnect();
  }, [medir]);

  return (
    <div
      className={`relative flex flex-col ${className}`}
      onPointerEnter={() => setDentro(true)}
      onPointerLeave={() => setDentro(false)}
    >
      <Tag
        ref={ref as never}
        onScroll={medir}
        className={`tyba-sem-barra min-h-0 flex-1 overflow-y-auto ${
          borda.antes ? "tyba-fade-y--ini" : ""
        } ${borda.depois ? "tyba-fade-y--fim" : ""} ${scrollClassName}`}
      >
        {children}
      </Tag>
      {/* Fora da caixa que rola e fora da máscara, como na faixa de abas:
          dentro, o filete rolaria junto e o esmaecimento o apagaria nas
          pontas. */}
      {showFilete && (borda.antes || borda.depois) && (
        <div
          aria-hidden
          className={`tyba-filete-y ${dentro ? "tyba-filete--vivo" : ""} ${fileteClassName}`}
          style={{ top: `${marca.topo}%`, height: `${marca.altura}%` }}
        />
      )}
    </div>
  );
}
