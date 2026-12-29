import { useRef, type PointerEvent } from 'react';
import type { CopyBundle } from '../content';

interface ArchitectureStackProps {
  diagramLabel: string;
  layers: CopyBundle['craft']['layers'];
}

export function ArchitectureStack({ diagramLabel, layers }: ArchitectureStackProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);

  const handlePointerMove = (e: PointerEvent<HTMLDivElement>) => {
    const el = containerRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const rx = ((e.clientX - rect.left) / rect.width - 0.5) * 2;
    const ry = ((e.clientY - rect.top) / rect.height - 0.5) * 2;
    el.style.setProperty('--stack-mx', `${((e.clientX - rect.left) / rect.width) * 100}%`);
    el.style.setProperty('--stack-my', `${((e.clientY - rect.top) / rect.height) * 100}%`);
    el.style.setProperty('--stack-rx', `${(-ry * 4.5).toFixed(2)}deg`);
    el.style.setProperty('--stack-ry', `${(rx * 5.5).toFixed(2)}deg`);
  };

  const handlePointerLeave = () => {
    const el = containerRef.current;
    if (!el) return;
    el.style.setProperty('--stack-rx', '0deg');
    el.style.setProperty('--stack-ry', '0deg');
  };

  return (
    <div
      ref={containerRef}
      className="arch-stack-stage"
      role="img"
      aria-label={diagramLabel}
      onPointerMove={handlePointerMove}
      onPointerLeave={handlePointerLeave}
    >
      <div className="arch-stack-prism" aria-hidden="true" />
      <div className="arch-stack-layers">
        {layers.map((layer, index) => (
          <div
            key={layer.title}
            className="arch-plane glass-panel"
            style={{
              '--plane-depth': `${index}`,
            } as React.CSSProperties}
          >
            <div className="arch-plane-header">
              <span className="arch-plane-title">{layer.title}</span>
              <span className="arch-plane-line" aria-hidden="true" />
            </div>
            <p className="arch-plane-detail">{layer.detail}</p>
          </div>
        ))}
      </div>
    </div>
  );
}
