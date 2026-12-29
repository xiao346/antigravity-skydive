import {
  useEffect,
  useId,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent,
} from 'react';
import {
  BUILD_COMMANDS,
  COPY,
  RELEASE_INFO,
  type Lang,
  type OrbDemoState,
} from './content';
import { GlassOrb } from './components/GlassOrb';
import { CapabilityWorkbench } from './components/CapabilityWorkbench';
import { ArchitectureStack } from './components/ArchitectureStack';

export function App() {
  const [lang, setLang] = useState<Lang>('zh');
  const [orbState, setOrbState] = useState<OrbDemoState>('idle');
  const [motionPaused, setMotionPaused] = useState(false);
  const [scrolled, setScrolled] = useState(false);
  const [orbSize, setOrbSize] = useState<number>(() =>
    typeof window !== 'undefined' && window.innerWidth < 640 ? 192 : 228,
  );
  const [copied, setCopied] = useState(false);

  const orbStageRef = useRef<HTMLDivElement | null>(null);
  const orbTabRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const mouseOffsetRef = useRef<{ x: number; y: number }>({ x: 0, y: 0 });
  const voiceLevelRef = useRef<number>(0);
  const pulseRafRef = useRef<number>(0);

  const orbGroupId = useId();
  const copy = COPY[lang];

  useEffect(() => {
    document.documentElement.lang = copy.htmlLang;
    document.title = copy.pageTitle;
  }, [copy.htmlLang, copy.pageTitle]);

  useEffect(() => {
    const onScroll = () => {
      setScrolled(window.scrollY > 24);
    };
    onScroll();
    window.addEventListener('scroll', onScroll, { passive: true });
    return () => window.removeEventListener('scroll', onScroll);
  }, []);

  useEffect(() => {
    const onResize = () => {
      setOrbSize(window.innerWidth < 640 ? 192 : 228);
    };
    window.addEventListener('resize', onResize, { passive: true });
    return () => window.removeEventListener('resize', onResize);
  }, []);

  useEffect(() => {
    return () => {
      if (pulseRafRef.current) {
        cancelAnimationFrame(pulseRafRef.current);
      }
    };
  }, []);

  const triggerOrbPulse = () => {
    if (pulseRafRef.current) {
      cancelAnimationFrame(pulseRafRef.current);
    }
    const start = performance.now();
    const duration = 1150;
    const step = (now: number) => {
      const progress = Math.min(1, (now - start) / duration);
      const env = Math.sin(progress * Math.PI) * (1 - progress * 0.35);
      voiceLevelRef.current = Math.max(0, env * 0.92);
      if (progress < 1) {
        pulseRafRef.current = requestAnimationFrame(step);
      } else {
        voiceLevelRef.current = 0;
        pulseRafRef.current = 0;
      }
    };
    pulseRafRef.current = requestAnimationFrame(step);
  };

  const handleHeroStagePointerMove = (e: PointerEvent<HTMLDivElement>) => {
    const stage = orbStageRef.current;
    if (!stage) return;
    const rect = stage.getBoundingClientRect();
    const nx = ((e.clientX - rect.left) / rect.width) * 2 - 1;
    const ny = ((e.clientY - rect.top) / rect.height) * 2 - 1;
    mouseOffsetRef.current = {
      x: Math.max(-1, Math.min(1, nx)),
      y: Math.max(-1, Math.min(1, ny)),
    };
    stage.style.setProperty('--mx', `${((e.clientX - rect.left) / rect.width) * 100}%`);
    stage.style.setProperty('--my', `${((e.clientY - rect.top) / rect.height) * 100}%`);
  };

  const handleHeroStagePointerLeave = () => {
    mouseOffsetRef.current = { x: 0, y: 0 };
  };

  const activeOrbMeta =
    copy.hero.orbStates.find((s) => s.id === orbState) ?? copy.hero.orbStates[0];
  const currentOrbIdx = copy.hero.orbStates.findIndex((s) => s.id === orbState);

  const handleOrbStateKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const count = copy.hero.orbStates.length;
    let next = currentOrbIdx;
    if (e.key === 'ArrowRight') {
      next = (currentOrbIdx + 1) % count;
    } else if (e.key === 'ArrowLeft') {
      next = (currentOrbIdx - 1 + count) % count;
    } else if (e.key === 'Home') {
      next = 0;
    } else if (e.key === 'End') {
      next = count - 1;
    } else {
      return;
    }
    e.preventDefault();
    setOrbState(copy.hero.orbStates[next].id);
    orbTabRefs.current[next]?.focus();
  };

  const handleCopyCommands = async () => {
    try {
      await navigator.clipboard.writeText(BUILD_COMMANDS);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2400);
    } catch {
      setCopied(false);
    }
  };

  return (
    <div id="top" className="page-shell">
      <div className="ambient-backdrop" aria-hidden="true">
        <div className="ambient-caustic ambient-caustic--sapphire" />
        <div className="ambient-caustic ambient-caustic--cyan" />
        <div className="ambient-caustic ambient-caustic--champagne" />
      </div>

      <header className={`site-header${scrolled ? ' is-scrolled' : ''}`}>
        <a href="#main-content" className="skip-link visually-hidden">
          {copy.skipToContent}
        </a>
        <div className="container header-inner">
          <a href="#top" className="brand-wordmark">
            <img
              className="brand-mark-svg"
              src="/skye-icon.png"
              width={28}
              height={28}
              alt=""
              aria-hidden="true"
            />
            <span className="brand-name-en">Skye</span>
            <span className="brand-name-zh">{copy.brandSub}</span>
          </a>

          <nav aria-label={copy.navAriaLabel} className="site-nav">
            <a href="#control">{copy.nav.control}</a>
            <a href="#capabilities">{copy.nav.capabilities}</a>
            <a href="#architecture">{copy.nav.architecture}</a>
            <a href="#download">{copy.nav.download}</a>
            <a href={RELEASE_INFO.repoUrl} target="_blank" rel="noreferrer">
              {copy.nav.github}
            </a>
          </nav>

          <div className="header-actions">
            <div
              className="lang-switch"
              role="radiogroup"
              aria-label={copy.langSwitchLabel}
            >
              <button
                type="button"
                role="radio"
                aria-checked={lang === 'zh'}
                className={`lang-option${lang === 'zh' ? ' is-active' : ''}`}
                onClick={() => setLang('zh')}
              >
                中文
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={lang === 'en'}
                className={`lang-option${lang === 'en' ? ' is-active' : ''}`}
                onClick={() => setLang('en')}
              >
                EN
              </button>
            </div>

            <a href={RELEASE_INFO.downloadUrl} className="header-cta">
              {copy.nav.cta}
            </a>
          </div>
        </div>
      </header>

      <main id="main-content" tabIndex={-1}>
        <section
          ref={orbStageRef}
          className={`hero-section${
            orbState === 'awaiting_confirm' ? ' is-shield-state' : ''
          }`}
          onPointerMove={handleHeroStagePointerMove}
          onPointerLeave={handleHeroStagePointerLeave}
        >
          <div className="container hero-inner">
            <div className="hero-copy">
              <h1 className={`hero-title${lang === 'en' ? ' is-en' : ''}`}>{copy.hero.title}</h1>
              <p className="hero-subtitle">{copy.hero.subtitle}</p>
              <div className="hero-action">
                <a href={RELEASE_INFO.downloadUrl} className="primary-cta">
                  <svg
                    viewBox="0 0 20 20"
                    width="18"
                    height="18"
                    fill="none"
                    aria-hidden="true"
                  >
                    <path
                      d="M10 3.2V12.4M10 12.4L6.4 8.8M10 12.4L13.6 8.8M3.8 15.8H16.2"
                      stroke="currentColor"
                      strokeWidth="1.8"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                  <span>{copy.hero.cta}</span>
                </a>
                <p className="hero-meta tabular">{copy.hero.metaLine}</p>
              </div>
            </div>

            <div
              className="hero-orb-stage"
              aria-label={copy.hero.orbStageLabel}
            >
              <div className="orb-pedestal">
                <div
                  className={`orb-caustic-floor orb-caustic-floor--${orbState}`}
                  aria-hidden="true"
                />
                <button
                  type="button"
                  className="orb-interactive-button"
                  aria-label={copy.hero.orbInteractHint}
                  onClick={triggerOrbPulse}
                >
                  <GlassOrb
                    size={orbSize}
                    state={orbState}
                    mouseOffsetRef={mouseOffsetRef}
                    voiceLevelRef={voiceLevelRef}
                    paused={motionPaused}
                  />
                </button>
              </div>

              <div className="orb-glass-dock glass-panel">
                <div className="orb-status-readout" aria-live="polite">
                  <p className="orb-status-headline">{activeOrbMeta.headline}</p>
                  <p className="orb-status-detail">{activeOrbMeta.detail}</p>
                </div>

                <div className="orb-stage-controls">
                  <div
                    className="orb-state-switch"
                    role="tablist"
                    aria-label={copy.hero.orbStateGroupLabel}
                    onKeyDown={handleOrbStateKeyDown}
                  >
                    {copy.hero.orbStates.map((item, idx) => {
                      const selected = item.id === orbState;
                      return (
                        <button
                          key={item.id}
                          ref={(el) => {
                            orbTabRefs.current[idx] = el;
                          }}
                          type="button"
                          role="tab"
                          id={`${orbGroupId}-${item.id}`}
                          aria-selected={selected}
                          tabIndex={selected ? 0 : -1}
                          className={`orb-state-tab${selected ? ' is-selected' : ''}${
                            item.id === 'awaiting_confirm' ? ' is-shield' : ''
                          }`}
                          onClick={() => setOrbState(item.id)}
                        >
                          {item.label}
                        </button>
                      );
                    })}
                  </div>

                  <button
                    type="button"
                    className="motion-toggle-link"
                    onClick={() => setMotionPaused((prev) => !prev)}
                  >
                    {motionPaused ? copy.hero.resumeMotion : copy.hero.pauseMotion}
                  </button>
                </div>
              </div>
            </div>
          </div>
        </section>

        <section id="control" className="section section-control reveal-section">
          <div className="container">
            <div className="section-header">
              <h2>{copy.controlShowcase.heading}</h2>
              <p className="section-subtitle">{copy.controlShowcase.subtitle}</p>
            </div>

            <div className="control-grid glass-panel">
              {copy.controlShowcase.items.map((item) => (
                <article key={item.title} className="control-cell">
                  <p className="control-prompt">{item.prompt}</p>
                  <h3 className="control-title">{item.title}</h3>
                  <p className="control-desc">{item.description}</p>
                  <ol className="control-steps">
                    {item.steps.map((step) => (
                      <li key={step} className="control-step-item">
                        {step}
                      </li>
                    ))}
                  </ol>
                </article>
              ))}
            </div>
          </div>
        </section>

        <CapabilityWorkbench copy={copy.workbench} />

        <section id="architecture" className="section section-craft reveal-section">
          <div className="container">
            <div className="section-header">
              <h2>{copy.craft.heading}</h2>
              <p className="section-subtitle">{copy.craft.subtitle}</p>
            </div>

            <div className="craft-split">
              <div className="craft-list">
                {copy.craft.items.map((item) => (
                  <article key={item.title} className="craft-row">
                    <h3>{item.title}</h3>
                    <p>{item.body}</p>
                  </article>
                ))}
              </div>

              <ArchitectureStack
                diagramLabel={copy.craft.diagramLabel}
                layers={copy.craft.layers}
              />
            </div>
          </div>
        </section>

        <section id="download" className="section section-download reveal-section">
          <div className="container">
            <div className="section-header">
              <h2>{copy.download.heading}</h2>
              <p className="section-subtitle">{copy.download.subtitle}</p>
            </div>

            <div className="download-panel glass-panel">
              <div className="download-primary-col">
                <a href={RELEASE_INFO.downloadUrl} className="primary-cta download-cta">
                  <svg
                    viewBox="0 0 20 20"
                    width="18"
                    height="18"
                    fill="none"
                    aria-hidden="true"
                  >
                    <path
                      d="M10 3.2V12.4M10 12.4L6.4 8.8M10 12.4L13.6 8.8M3.8 15.8H16.2"
                      stroke="currentColor"
                      strokeWidth="1.8"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                  <span className="tabular">{copy.download.primaryCta}</span>
                </a>

                <p className="download-alt-link-wrap">
                  <a
                    href={RELEASE_INFO.releasesUrl}
                    target="_blank"
                    rel="noreferrer"
                    className="inline-link"
                  >
                    {copy.download.allReleasesLink}
                  </a>
                </p>

                <dl className="download-specs">
                  {copy.download.specs.map((spec) => (
                    <div key={spec.label} className="download-spec-row">
                      <dt>{spec.label}</dt>
                      <dd className="tabular">{spec.value}</dd>
                    </div>
                  ))}
                </dl>
              </div>

              <div className="download-source-col">
                <h3>{copy.download.sourceHeading}</h3>
                <p>{copy.download.sourceBody}</p>

                <pre className="source-command-block">
                  <code>{BUILD_COMMANDS}</code>
                </pre>

                <div className="source-actions">
                  <button
                    type="button"
                    className="subtle-control-btn"
                    onClick={handleCopyCommands}
                  >
                    {copied ? copy.download.copiedLabel : copy.download.copyCommandsLabel}
                  </button>
                  <a
                    href={RELEASE_INFO.repoUrl}
                    target="_blank"
                    rel="noreferrer"
                    className="inline-link"
                  >
                    {copy.download.githubLinkLabel}
                  </a>
                </div>
                <span className="visually-hidden" aria-live="polite">
                  {copied ? copy.download.copiedLabel : ''}
                </span>
              </div>
            </div>
          </div>
        </section>
      </main>

      <footer className="site-footer">
        <div className="container footer-inner">
          <div className="footer-brand">
            <span className="footer-wordmark">Skye</span>
            <p className="footer-tagline">{copy.footer.tagline}</p>
          </div>

          <div className="footer-links">
            <a href={RELEASE_INFO.repoUrl} target="_blank" rel="noreferrer">
              {copy.footer.github}
            </a>
            <a href={RELEASE_INFO.releasesUrl} target="_blank" rel="noreferrer">
              {copy.footer.releases}
            </a>
            <a href={RELEASE_INFO.licenseUrl} target="_blank" rel="noreferrer">
              {copy.footer.license}
            </a>
          </div>

          <p className="footer-copyright tabular">{copy.footer.copyright}</p>
        </div>
      </footer>
    </div>
  );
}
