import { useId, useRef, useState, type KeyboardEvent } from 'react';
import type { CopyBundle } from '../content';

interface CapabilityWorkbenchProps {
  copy: CopyBundle['workbench'];
}

type TabId = CopyBundle['workbench']['tabs'][number]['id'];

export function CapabilityWorkbench({ copy }: CapabilityWorkbenchProps) {
  const baseId = useId();
  const [activeTab, setActiveTab] = useState<TabId>('voice');
  const tabRefs = useRef<Array<HTMLButtonElement | null>>([]);

  // Interactive demo sub-states
  const [voiceMode, setVoiceMode] = useState<'wake' | 'ptt' | 'correct'>('wake');
  const [visionLayer, setVisionLayer] = useState<'uia' | 'som' | 'overlay'>('uia');
  const [selectedTargetId, setSelectedTargetId] = useState<string>('export');
  const [safetyState, setSafetyState] = useState<'armed' | 'risk' | 'stopped' | 'approved' | 'rejected'>('armed');
  const [selectedToolIdx, setSelectedToolIdx] = useState<number>(1);

  const currentTabIndex = copy.tabs.findIndex((t) => t.id === activeTab);

  const handleTabKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const count = copy.tabs.length;
    let next = currentTabIndex;
    if (e.key === 'ArrowRight') {
      next = (currentTabIndex + 1) % count;
    } else if (e.key === 'ArrowLeft') {
      next = (currentTabIndex - 1 + count) % count;
    } else if (e.key === 'Home') {
      next = 0;
    } else if (e.key === 'End') {
      next = count - 1;
    } else {
      return;
    }
    e.preventDefault();
    const nextTab = copy.tabs[next];
    setActiveTab(nextTab.id);
    const btn = tabRefs.current[next];
    btn?.focus();
    btn?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  };

  const activeVoice =
    copy.voiceDemo.modes.find((m) => m.id === voiceMode) ?? copy.voiceDemo.modes[0];
  const activeLayer =
    copy.visionDemo.layers.find((l) => l.id === visionLayer) ?? copy.visionDemo.layers[0];
  const activeTarget =
    copy.visionDemo.targets.find((t) => t.id === selectedTargetId) ?? copy.visionDemo.targets[0];
  const activeTool = copy.engineDemo.tools[selectedToolIdx] ?? copy.engineDemo.tools[0];

  const tabMeta = copy.tabs[currentTabIndex] ?? copy.tabs[0];

  return (
    <section id="capabilities" className="section section-workbench reveal-section">
      <div className="container">
        <div className="section-header">
          <h2>{copy.heading}</h2>
          <p className="section-subtitle">{copy.subtitle}</p>
        </div>

        <div className="workbench-shell glass-panel">
          <div className="workbench-tablist-wrap">
            <div
              role="tablist"
              aria-label={copy.tablistLabel}
              className="workbench-tablist"
              onKeyDown={handleTabKeyDown}
            >
              {copy.tabs.map((tab, idx) => {
                const selected = tab.id === activeTab;
                return (
                  <button
                    key={tab.id}
                    ref={(el) => {
                      tabRefs.current[idx] = el;
                    }}
                    type="button"
                    role="tab"
                    id={`${baseId}-tab-${tab.id}`}
                    aria-selected={selected}
                    tabIndex={selected ? 0 : -1}
                    className={`workbench-tab${selected ? ' is-selected' : ''}`}
                    onClick={() => {
                      setActiveTab(tab.id);
                      tabRefs.current[idx]?.scrollIntoView({
                        block: 'nearest',
                        inline: 'nearest',
                      });
                    }}
                  >
                    {tab.label}
                  </button>
                );
              })}
            </div>
          </div>

          <div className="workbench-panels">
            <div
              role="tabpanel"
              aria-labelledby={`${baseId}-tab-${tabMeta.id}`}
              className="workbench-panel-grid"
            >
              <div className="workbench-copy">
                <div className="workbench-copy-head">
                  <h3>{tabMeta.heading}</h3>
                  <p>{tabMeta.description}</p>
                </div>

                <dl className="workbench-highlights">
                  {tabMeta.highlights.map((item) => (
                    <div key={item.metric} className="workbench-highlight-row">
                      <dt className="tabular">{item.metric}</dt>
                      <dd>{item.detail}</dd>
                    </div>
                  ))}
                </dl>

                {activeTab === 'voice' && (
                  <div className="workbench-controls-block">
                    <div
                      className="segmented-control"
                      role="radiogroup"
                      aria-label={copy.voiceDemo.modeGroupLabel}
                    >
                      {copy.voiceDemo.modes.map((m) => (
                        <button
                          key={m.id}
                          type="button"
                          role="radio"
                          aria-checked={voiceMode === m.id}
                          className={`segment-item${voiceMode === m.id ? ' is-active' : ''}`}
                          onClick={() => setVoiceMode(m.id)}
                        >
                          {m.label}
                        </button>
                      ))}
                    </div>
                    <p className="control-footnote">{activeVoice.caption}</p>
                  </div>
                )}

                {activeTab === 'vision' && (
                  <div className="workbench-controls-block">
                    <div
                      className="segmented-control"
                      role="radiogroup"
                      aria-label={copy.visionDemo.layerGroupLabel}
                    >
                      {copy.visionDemo.layers.map((layer) => (
                        <button
                          key={layer.id}
                          type="button"
                          role="radio"
                          aria-checked={visionLayer === layer.id}
                          className={`segment-item${visionLayer === layer.id ? ' is-active' : ''}`}
                          onClick={() => setVisionLayer(layer.id)}
                        >
                          {layer.label}
                        </button>
                      ))}
                    </div>
                    <p className="control-footnote">{activeLayer.summary}</p>
                  </div>
                )}

                {activeTab === 'safety' && (
                  <div className="workbench-controls-block">
                    <div
                      className="segmented-control"
                      role="radiogroup"
                      aria-label={copy.safetyDemo.modeGroupLabel}
                    >
                      <button
                        type="button"
                        role="radio"
                        aria-checked={safetyState === 'risk'}
                        className={`segment-item${safetyState === 'risk' ? ' is-active' : ''}`}
                        onClick={() => setSafetyState('risk')}
                      >
                        {copy.safetyDemo.triggerRiskLabel}
                      </button>
                      <button
                        type="button"
                        role="radio"
                        aria-checked={safetyState === 'stopped'}
                        className={`segment-item${safetyState === 'stopped' ? ' is-active' : ''}`}
                        onClick={() => setSafetyState('stopped')}
                      >
                        {copy.safetyDemo.triggerStopLabel}
                      </button>
                      <button
                        type="button"
                        role="radio"
                        aria-checked={safetyState === 'armed'}
                        className={`segment-item${safetyState === 'armed' ? ' is-active' : ''}`}
                        onClick={() => setSafetyState('armed')}
                      >
                        {copy.safetyDemo.resetLabel}
                      </button>
                    </div>
                  </div>
                )}

                {activeTab === 'engine' && (
                  <div className="workbench-controls-block">
                    <div className="engine-stack-list">
                      {copy.engineDemo.stackLabels.map((item) => (
                        <div key={item} className="engine-stack-row">
                          <span className="engine-stack-dot" aria-hidden="true" />
                          <span>{item}</span>
                        </div>
                      ))}
                    </div>
                  </div>
                )}
              </div>

              <div className="workbench-stage">
                {activeTab === 'voice' && (
                  <div className="stage-canvas stage-voice">
                    <div className="voice-prompt-line">{activeVoice.triggerText}</div>

                    <div className="voice-wave" aria-hidden="true">
                      {[26, 52, 84, 68, 96, 44, 78, 92, 58, 86, 40, 64, 76, 48, 30].map(
                        (height, idx) => (
                          <span
                            key={idx}
                            className={`voice-bar voice-bar--${voiceMode}`}
                            style={{
                              height: `${height}%`,
                              animationDelay: `${idx * 70}ms`,
                            }}
                          />
                        ),
                      )}
                    </div>

                    <dl className="stage-readout-list">
                      <div className="stage-readout-row">
                        <dt>{copy.voiceDemo.heardLabel}</dt>
                        <dd>{activeVoice.heardText}</dd>
                      </div>
                      <div className="stage-readout-row">
                        <dt>{copy.voiceDemo.resolvedLabel}</dt>
                        <dd className="is-accent">{activeVoice.resolvedText}</dd>
                      </div>
                      <div className="stage-readout-row">
                        <dt>{activeVoice.metricLabel}</dt>
                        <dd className="tabular">{activeVoice.metricValue}</dd>
                      </div>
                    </dl>
                  </div>
                )}

                {activeTab === 'vision' && (
                  <div className="stage-canvas stage-vision">
                    <div className="vision-surface">
                      <svg
                        className="vision-bezier-svg"
                        viewBox="0 0 100 100"
                        preserveAspectRatio="none"
                        aria-hidden="true"
                      >
                        <defs>
                          <linearGradient id={`${baseId}-curve`} x1="0%" y1="100%" x2="100%" y2="0%">
                            <stop offset="0%" stopColor="rgba(15, 23, 42, 0.14)" />
                            <stop offset="100%" stopColor="rgba(24, 85, 244, 0.85)" />
                          </linearGradient>
                        </defs>
                        <path
                          d={`M 10 90 C 20 72, ${activeTarget.x + activeTarget.w * 0.45} ${
                            activeTarget.y + activeTarget.h + 18
                          }, ${activeTarget.x + activeTarget.w - 3.5} ${
                            activeTarget.y + activeTarget.h - 3.5
                          }`}
                          fill="none"
                          stroke={`url(#${baseId}-curve)`}
                          strokeWidth="1.25"
                          strokeDasharray={visionLayer === 'overlay' ? '0' : '2.2 2'}
                        />
                      </svg>
                      <span
                        className="vision-cursor-dot"
                        style={{
                          left: `${activeTarget.x + activeTarget.w - 3.5}%`,
                          top: `${activeTarget.y + activeTarget.h - 3.5}%`,
                        }}
                        aria-hidden="true"
                      />

                      {copy.visionDemo.targets.map((target) => {
                        const isSelected = target.id === activeTarget.id;
                        return (
                          <button
                            key={target.id}
                            type="button"
                            className={`vision-target vision-target--${visionLayer}${
                              isSelected ? ' is-selected' : ''
                            }`}
                            style={{
                              left: `${target.x}%`,
                              top: `${target.y}%`,
                              width: `${target.w}%`,
                              height: `${target.h}%`,
                            }}
                            onClick={() => setSelectedTargetId(target.id)}
                          >
                            {visionLayer === 'som' && (
                              <span className="vision-som-index tabular">{target.somIndex}</span>
                            )}
                            <span className="vision-target-title">{target.title}</span>
                          </button>
                        );
                      })}
                    </div>

                    <div className="vision-inspector">
                      <div className="vision-inspector-main">
                        <p className="vision-callout">{activeTarget.callout}</p>
                        <p className="vision-meta tabular">
                          {activeTarget.uiaRole} · {activeTarget.pattern}
                        </p>
                      </div>
                      <p className="vision-caption">{copy.visionDemo.captureProtectedNote}</p>
                    </div>
                  </div>
                )}

                {activeTab === 'safety' && (
                  <div className={`stage-canvas stage-safety stage-safety--${safetyState}`}>
                    {safetyState === 'risk' && (
                      <div className="safety-dialog-preview" role="region" aria-live="polite">
                        <p className="safety-dialog-title">{copy.safetyDemo.riskTitle}</p>
                        <p className="safety-dialog-summary">{copy.safetyDemo.riskSummary}</p>
                        <p className="safety-dialog-rule">{copy.safetyDemo.riskRule}</p>
                        <div className="safety-dialog-actions">
                          <button
                            type="button"
                            className="safety-btn safety-btn--reject"
                            onClick={() => setSafetyState('rejected')}
                          >
                            {copy.safetyDemo.rejectLabel}
                          </button>
                          <button
                            type="button"
                            className="safety-btn safety-btn--approve"
                            onClick={() => setSafetyState('approved')}
                          >
                            {copy.safetyDemo.approveLabel}
                          </button>
                        </div>
                      </div>
                    )}

                    {safetyState === 'stopped' && (
                      <div className="safety-state-view is-danger" aria-live="polite">
                        <div className="safety-pulse-ring" aria-hidden="true" />
                        <p className="safety-state-title">{copy.safetyDemo.stoppedTitle}</p>
                        <p className="safety-state-body">{copy.safetyDemo.stoppedDetail}</p>
                        <p className="safety-state-metric tabular">
                          {copy.safetyDemo.stoppedLatency}
                        </p>
                      </div>
                    )}

                    {(safetyState === 'armed' ||
                      safetyState === 'approved' ||
                      safetyState === 'rejected') && (
                      <div className="safety-state-view" aria-live="polite">
                        <div className="safety-shield-glyph" aria-hidden="true">
                          <svg viewBox="0 0 48 48" width="44" height="44" fill="none">
                            <path
                              d="M24 5L39 11.5V23.5C39 33.4 32.5 40.8 24 43.5C15.5 40.8 9 33.4 9 23.5V11.5L24 5Z"
                              stroke="currentColor"
                              strokeWidth="2"
                            />
                            <path
                              d="M17.5 24.5L22 29L31.5 19.5"
                              stroke="currentColor"
                              strokeWidth="2.2"
                              strokeLinecap="round"
                              strokeLinejoin="round"
                            />
                          </svg>
                        </div>
                        <p className="safety-state-title">{copy.safetyDemo.normalStatus}</p>
                        <p className="safety-state-body">
                          {safetyState === 'rejected'
                            ? copy.safetyDemo.rejectedStatus
                            : safetyState === 'approved'
                              ? copy.safetyDemo.approvedStatus
                              : copy.safetyDemo.normalDetail}
                        </p>
                      </div>
                    )}
                  </div>
                )}

                {activeTab === 'engine' && (
                  <div className="stage-canvas stage-engine">
                    <div
                      className="mcp-tool-list"
                      role="radiogroup"
                      aria-label={copy.engineDemo.toolsGroupLabel}
                    >
                      {copy.engineDemo.tools.map((tool, index) => {
                        const isSelected = index === selectedToolIdx;
                        return (
                          <button
                            key={tool.name}
                            type="button"
                            role="radio"
                            aria-checked={isSelected}
                            className={`mcp-tool-btn${isSelected ? ' is-selected' : ''}`}
                            onClick={() => setSelectedToolIdx(index)}
                          >
                            {tool.name}
                          </button>
                        );
                      })}
                    </div>

                    <div className="mcp-tool-detail" aria-live="polite">
                      <p className="mcp-tool-name">{activeTool.name}</p>
                      <p className="mcp-tool-summary">{activeTool.summary}</p>
                      <p className="mcp-tool-effect">{activeTool.effect}</p>
                    </div>
                  </div>
                )}
              </div>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
