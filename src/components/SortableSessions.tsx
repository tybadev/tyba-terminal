import { useEffect, useState, type ReactNode } from "react";
import {
  DndContext,
  PointerSensor,
  closestCenter,
  useSensor,
  useSensors,
  type DragEndEvent,
} from "@dnd-kit/core";
import {
  SortableContext,
  arrayMove,
  useSortable,
  verticalListSortingStrategy,
} from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";

/** Onde a linha arrastada cai: antes de `anchor` ou, com `after`, depois. */
export type SessionMove = { id: string; anchor: string; after: boolean };

/**
 * O movimento do arrasto em termos de âncora, o que o core recebe: descendo,
 * a linha fica depois do alvo; subindo, antes (a mesma regra do
 * `arrayMove`). `null` quando nada muda.
 */
export function sessionMoveOf(ids: string[], id: string, over: string): SessionMove | null {
  const from = ids.indexOf(id);
  const to = ids.indexOf(over);
  if (from < 0 || to < 0 || from === to) return null;
  return { id, anchor: over, after: from < to };
}

function SortableRow({ id, children }: { id: string; children: ReactNode }) {
  const { listeners, setNodeRef, transform, transition, isDragging } = useSortable({ id });
  return (
    <div
      ref={setNodeRef}
      // Só no eixo da lista: a linha não escapa para os lados.
      style={{
        transform: CSS.Translate.toString(transform && { ...transform, x: 0 }),
        transition,
      }}
      className={`flex shrink-0 flex-col ${isDragging ? "relative z-10 opacity-70" : ""}`}
      {...listeners}
    >
      {children}
    </div>
  );
}

/**
 * Um grupo da lista lateral com as linhas arrastáveis (só dentro dele). A
 * ordem é do core: ao soltar, `onMove` manda o movimento e a ordem nova chega
 * pelo layout. Até ela chegar, a lista mostra onde a linha caiu, para não
 * voltar ao lugar antigo por um quadro.
 */
export function SortableSessions({
  ids,
  onMove,
  render,
}: {
  ids: string[];
  onMove: (move: SessionMove) => Promise<unknown>;
  render: (id: string) => ReactNode;
}) {
  const [dropped, setDropped] = useState<string[] | null>(null);
  const key = ids.join("\n");
  useEffect(() => setDropped(null), [key]);
  const shown = dropped ?? ids;
  // Distância mínima: clique continua sendo clique.
  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 5 } }),
  );

  const handleEnd = ({ active, over }: DragEndEvent) => {
    if (!over) return;
    const move = sessionMoveOf(shown, String(active.id), String(over.id));
    if (!move) return;
    setDropped(arrayMove(shown, shown.indexOf(move.id), shown.indexOf(move.anchor)));
    onMove(move).catch(() => setDropped(null));
  };

  return (
    <DndContext sensors={sensors} collisionDetection={closestCenter} onDragEnd={handleEnd}>
      <SortableContext items={shown} strategy={verticalListSortingStrategy}>
        {shown.map((id) => (
          <SortableRow key={id} id={id}>
            {render(id)}
          </SortableRow>
        ))}
      </SortableContext>
    </DndContext>
  );
}
