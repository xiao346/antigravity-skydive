export type Lang = 'zh' | 'en';

export type OrbDemoState =
  | 'idle'
  | 'listening'
  | 'thinking'
  | 'acting'
  | 'awaiting_confirm';

export const RELEASE_INFO = {
  version: '1.0.0',
  installerName: 'Skye_1.0.0_x64-setup.exe',
  installerSize: '4.11 MB',
  sha256: '7d8259c474682f956d69c11eac424359558cd78040c8c298cb407c4963c67f1e',
  downloadUrl:
    'https://github.com/xiao346/antigravity-skydive/releases/download/v1.0.0/Skye_1.0.0_x64-setup.exe',
  releasesUrl: 'https://github.com/xiao346/antigravity-skydive/releases/latest',
  repoUrl: 'https://github.com/xiao346/antigravity-skydive',
  licenseUrl: 'https://github.com/xiao346/antigravity-skydive/blob/main/LICENSE',
};

export interface OrbStateMeta {
  id: OrbDemoState;
  label: string;
  headline: string;
  detail: string;
}

export interface McpToolInfo {
  name: string;
  summary: string;
  effect: string;
}

export interface CopyBundle {
  htmlLang: string;
  pageTitle: string;
  skipToContent: string;
  navAriaLabel: string;
  brandSub: string;
  nav: {
    capabilities: string;
    architecture: string;
    download: string;
    github: string;
    cta: string;
  };
  langSwitchLabel: string;
  hero: {
    title: string;
    subtitle: string;
    cta: string;
    metaLine: string;
    orbStageLabel: string;
    orbStateGroupLabel: string;
    orbInteractHint: string;
    pauseMotion: string;
    resumeMotion: string;
    orbStates: OrbStateMeta[];
  };
  workbench: {
    heading: string;
    subtitle: string;
    tablistLabel: string;
    tabs: {
      id: 'voice' | 'vision' | 'safety' | 'engine';
      label: string;
      heading: string;
      description: string;
    }[];
    voiceDemo: {
      modeGroupLabel: string;
      modes: {
        id: 'wake' | 'ptt' | 'correct';
        label: string;
        triggerText: string;
        heardText: string;
        resolvedText: string;
        caption: string;
        metricLabel: string;
        metricValue: string;
      }[];
      heardLabel: string;
      resolvedLabel: string;
    };
    visionDemo: {
      layerGroupLabel: string;
      layers: {
        id: 'uia' | 'som' | 'overlay';
        label: string;
        summary: string;
      }[];
      targets: {
        id: string;
        somIndex: string;
        title: string;
        uiaRole: string;
        pattern: string;
        callout: string;
        x: number;
        y: number;
        w: number;
        h: number;
      }[];
      inspectPrompt: string;
      captureProtectedNote: string;
    };
    safetyDemo: {
      modeGroupLabel: string;
      triggerRiskLabel: string;
      triggerStopLabel: string;
      resetLabel: string;
      normalStatus: string;
      normalDetail: string;
      riskTitle: string;
      riskSummary: string;
      riskRule: string;
      approveLabel: string;
      rejectLabel: string;
      stoppedTitle: string;
      stoppedDetail: string;
      stoppedLatency: string;
      rejectedStatus: string;
      approvedStatus: string;
    };
    engineDemo: {
      toolsGroupLabel: string;
      stackLabels: [string, string, string];
      tools: McpToolInfo[];
    };
  };
  craft: {
    heading: string;
    subtitle: string;
    items: {
      title: string;
      body: string;
    }[];
    diagramLabel: string;
    layers: {
      title: string;
      detail: string;
    }[];
  };
  download: {
    heading: string;
    subtitle: string;
    primaryCta: string;
    allReleasesLink: string;
    specs: {
      label: string;
      value: string;
    }[];
    sourceHeading: string;
    sourceBody: string;
    githubLinkLabel: string;
    copyCommandsLabel: string;
    copiedLabel: string;
  };
  footer: {
    tagline: string;
    github: string;
    releases: string;
    license: string;
    copyright: string;
  };
}

export const COPY: Record<Lang, CopyBundle> = {
  zh: {
    htmlLang: 'zh-CN',
    pageTitle: '凌空 Skye | Windows 原生开源 AI 桌面伙伴',
    skipToContent: '跳到主要内容',
    navAriaLabel: '主导航',
    brandSub: '凌空',
    nav: {
      capabilities: '核心能力',
      architecture: '原生架构',
      download: '下载安装',
      github: 'GitHub',
      cta: '免费下载',
    },
    langSwitchLabel: '切换界面语言',
    hero: {
      title: '开口即达，桌面随心而动',
      subtitle:
        '凌空（Skye）是面向 Windows 的原生开源 AI 桌面伙伴，集成本地语音唤醒、双层屏幕感知与 1 毫秒物理急停。',
      cta: '下载 Windows 安装包',
      metaLine: `Windows 10 / 11 (x64) · v${RELEASE_INFO.version} · ${RELEASE_INFO.installerSize} · MIT 开源`,
      orbStageLabel: '凌空实时 WebGL2 流体光球交互预览',
      orbStateGroupLabel: '切换凌空光球运行状态',
      orbInteractHint: '移动指针可折射三维光丝，点击光球可触发声波共振',
      pauseMotion: '暂停动画',
      resumeMotion: '恢复动画',
      orbStates: [
        {
          id: 'idle',
          label: '待机',
          headline: '零重力呼吸待机',
          detail: '核显低功耗 30 FPS 柔光漂浮，无边框融入任意亮暗壁纸。',
        },
        {
          id: 'listening',
          label: '聆听',
          headline: '本地语音实时共振',
          detail: 'SenseVoice Small INT8 本地识别声波，全程不上传原始麦克风音频。',
        },
        {
          id: 'thinking',
          label: '思考',
          headline: '屏幕语义与规划推演',
          detail: '通过 Antigravity ACP 接入快速大脑，即时结合前台窗口上下文规划动作。',
        },
        {
          id: 'acting',
          label: '执行',
          headline: '贝塞尔顺滑操控与引导',
          detail: '流光顺滑驱动鼠标与键入，144Hz 防录屏透明叠层同步高亮目标。',
        },
        {
          id: 'awaiting_confirm',
          label: '安全拦截',
          headline: '本地高危风控与物理急停',
          detail: '命中转账、删除或系统安全操作时立即弹出本地确认；动鼠或双击 Esc 1 毫秒熔断。',
        },
      ],
    },
    workbench: {
      heading: '为真实桌面操控而生的核心能力',
      subtitle: '每一项交互都直接运行在 Windows 原生层，兼顾速度、视野清晰度与可控边界。',
      tablistLabel: '核心能力切换',
      tabs: [
        {
          id: 'voice',
          label: '远场语音与连续对话',
          heading: '脱手唤醒，连续发令',
          description:
            '本地运行 SenseVoice Small INT8 语音识别，支持 "sky" 远场唤醒与多语种近似音容错，唤醒后自动保持 15 秒连续追问窗口；也可自定义快捷键按住或单击说话。',
        },
        {
          id: 'vision',
          label: '双层感知与精准操控',
          heading: '看懂界面结构，落点清晰可见',
          description:
            '渐进式融合 Windows UI Automation 控件树与高 DPI 视觉标注（Set-of-Mark），配合贝塞尔曲线指针移动与 144Hz 防录屏透明引导叠层，每一步操作都直观透明。',
        },
        {
          id: 'safety',
          label: '物理急停与本地风控',
          heading: '随时可打断，敏感操作本地把关',
          description:
            '底层 Win32 钩子实时监听鼠标微动与双击 Esc，1 毫秒内物理终止一切自动化；涉及资金转账、文件删除、账号权限或系统安全的动作必须经过本地弹窗确认。',
        },
        {
          id: 'engine',
          label: '原生引擎与 MCP 生态',
          heading: 'Rust 轻量底座，开放桌面协议',
          description:
            '以 Rust 与 Tauri v2 构建单进程桌面引擎，默认直连 Antigravity ACP 热会话通道，同时内置本地鉴权 MCP 服务，将 6 项桌面观测与操控工具开放给任意外部智能体。',
        },
      ],
      voiceDemo: {
        modeGroupLabel: '切换语音交互场景',
        modes: [
          {
            id: 'wake',
            label: '远场唤醒',
            triggerText: '“sky，帮我把当前窗口整理到左侧”',
            heardText: 'sky 帮我把当前窗口整理到左侧',
            resolvedText: '命中唤醒词 · 开启 15 秒免唤醒连续对话窗口',
            caption: '内置三级防误唤醒过滤，远离麦克风或存在背景声时依然稳定识别。',
            metricLabel: '连续追问窗口',
            metricValue: '15 秒自动保持',
          },
          {
            id: 'ptt',
            label: '快捷键说话',
            triggerText: '单击或按住右 Alt，说完自动收音',
            heardText: '给这个表格补充一列季度合计',
            resolvedText: '1.4 秒尾静音自动停录 · 立即转入动作执行',
            caption: '默认绑定右 Alt，支持在设置面板中自由重绑任意组合键。',
            metricLabel: '尾静音判定',
            metricValue: '1.4 秒精准收束',
          },
          {
            id: 'correct',
            label: '同音语境纠偏',
            triggerText: '口语识别出现同音词时，零延迟对照当前屏幕纠偏',
            heardText: '打开桌面上的卫信然后发给李明',
            resolvedText: '结合前台窗口语义自动修正为：打开微信，联系李明',
            caption: '直接结合当前窗口标题与可见控件列表修正专有名词，无需额外网络往返。',
            metricLabel: '额外网络延迟',
            metricValue: '0 ms 本地修正',
          },
        ],
        heardLabel: '本地语音转写',
        resolvedLabel: '语义确认结果',
      },
      visionDemo: {
        layerGroupLabel: '选择屏幕感知图层',
        layers: [
          {
            id: 'uia',
            label: 'UIA 控件树',
            summary: '优先读取原生窗口语义、焦点状态与可调用模式，毫秒级锁定按钮坐标。',
          },
          {
            id: 'som',
            label: 'SoM 视觉标注',
            summary: '针对自绘或复杂画布自动叠加高 DPI 编号锚点，补齐视觉定位精度。',
          },
          {
            id: 'overlay',
            label: '144Hz 引导叠层',
            summary: '点击穿透且启用 WDA_EXCLUDEFROMCAPTURE，标注与光轨不会污染截图识别。',
          },
        ],
        targets: [
          {
            id: 'export',
            somIndex: '#01',
            title: '导出报表',
            uiaRole: 'Button · InvokePattern',
            pattern: '可点击控件 · 未提权前台窗口',
            callout: '即将通过贝塞尔轨迹点击“导出报表”',
            x: 10,
            y: 22,
            w: 36,
            h: 22,
          },
          {
            id: 'search',
            somIndex: '#02',
            title: '快速检索输入栏',
            uiaRole: 'Edit · ValuePattern',
            pattern: '无损 Unicode 中文输入通道',
            callout: '聚焦输入框并安全写入中文查询词',
            x: 52,
            y: 22,
            w: 38,
            h: 22,
          },
          {
            id: 'deploy',
            somIndex: '#03',
            title: '同步工作区设置',
            uiaRole: 'Button · TogglePattern',
            pattern: '每步操作前自动校验窗口焦点',
            callout: '高亮指引并等待当前步骤完成回执',
            x: 24,
            y: 58,
            w: 52,
            h: 24,
          },
        ],
        inspectPrompt: '点击下方任意界面元素，预览实时定位与引导效果',
        captureProtectedNote: '叠层防截屏保护已启用（WDA_EXCLUDEFROMCAPTURE）',
      },
      safetyDemo: {
        modeGroupLabel: '安全防护演示操作',
        triggerRiskLabel: '模拟触发高危操作',
        triggerStopLabel: '模拟 1 毫秒物理急停',
        resetLabel: '恢复待命演示',
        normalStatus: '风控守卫运行中',
        normalDetail: '当前所有鼠标轨迹与键入操作均处于 Win32 底层实时监护之下。',
        riskTitle: '检测到高风险本地操作',
        riskSummary: '即将执行“确认转账 ¥2,400.00 并提交订单”，请亲自确认是否放行。',
        riskRule: '命中本地规则：资金与支付安全拦截',
        approveLabel: '确认放行',
        rejectLabel: '拒绝并中止',
        stoppedTitle: '物理急停已触发',
        stoppedDetail: '检测到用户主动移动鼠标或双击 Esc，自动化动作与队列已在底层即刻清空。',
        stoppedLatency: '硬件钩子响应耗时约 1 ms',
        rejectedStatus: '已由用户本地拒绝，未执行任何点击。',
        approvedStatus: '已记录单次显式放行，执行完毕后自动恢复严格拦截。',
      },
      engineDemo: {
        toolsGroupLabel: '选择 MCP 桌面工具查看说明',
        stackLabels: [
          'Tauri v2 + WebGL2 流体界面',
          'Rust 原生核心 · Antigravity ACP',
          '本地鉴权 MCP 桌面桥接服务',
        ],
        tools: [
          {
            name: 'skydive_get_status',
            summary: '读取当前运行状态、工作模式、麦克风状态与权限提权信息。',
            effect: '让外部智能体准确感知凌空是否就绪或正处于急停状态。',
          },
          {
            name: 'skydive_observe_screen',
            summary: '采集多显示器布局、DPI 缩放、前台窗口及 UIA 与 SoM 屏幕快照。',
            effect: '提供结构化与视觉双层上下文，显著减少误点击。',
          },
          {
            name: 'skydive_draw_overlay',
            summary: '在 144Hz 防截屏透明叠层上绘制高亮框、指引箭头与步骤气泡。',
            effect: '无需接管鼠标也能直观手把手引导用户完成操作。',
          },
          {
            name: 'skydive_execute_batch',
            summary: '执行经过本地风控校验的鼠标点击、滚轮、快捷键与中文文本输入批次。',
            effect: '每步执行前校验焦点归属，命中高危规则时自动挂起等待人工确认。',
          },
          {
            name: 'skydive_clear_overlay',
            summary: '按标识或全局清除屏幕上的高亮框与引导标注。',
            effect: '任务结束后瞬时还原纯净桌面视野。',
          },
          {
            name: 'skydive_emergency_stop',
            summary: '立即中止当前执行批次并清空等待队列。',
            effect: '为外部自动化流程提供程序级硬熔断入口。',
          },
        ],
      },
    },
    craft: {
      heading: '贴近系统底层，轻盈而不打扰',
      subtitle: '不追求浮夸特效堆砌，而是把资源占用、隐私边界与开机即用的顺畅感打磨到位。',
      items: [
        {
          title: '语音留在本地设备',
          body: 'SenseVoice Small INT8 模型通过 ONNX Runtime 在本机运行。日常待机唤醒与语音转写均在本地完成，不向外部服务器上传原始录音。',
        },
        {
          title: '核显低功耗驱动光球',
          body: 'WebGL2 着色器固定优先低功耗集成显卡渲染，并按状态自适应帧率（交互 60 FPS、待机 30 FPS、静音 18 FPS），避免在双显卡笔记本上唤醒独显。',
        },
        {
          title: '单用户免管理员一键安装',
          body: 'Windows NSIS 安装包直接安装至当前用户目录，全程无需 UAC 管理员弹窗；首次启动自动探测已安装的 Antigravity 环境并引导就绪。',
        },
        {
          title: '自带 MCP 桥接与开源透明',
          body: '安装包内置桌面端与 skydive-mcp.exe，配合 MIT 开源仓库与完整插件配置，你可以自由审查每一行风控规则或接入自己的工作流。',
        },
      ],
      diagramLabel: '凌空 Windows 原生分层架构示意',
      layers: [
        {
          title: '交互表现层',
          detail: '无边框 WebGL2 流体光球 · 144Hz 防录屏引导叠层 · 本地风控弹窗',
        },
        {
          title: 'Rust 原生核心',
          detail: 'skydive-vision · skydive-input · skydive-voice · skydive-brain',
        },
        {
          title: 'Windows 系统原语',
          detail: 'UI Automation · SendInput 贝塞尔控制 · 1ms 低级钩子 · WDA 防截屏',
        },
        {
          title: '大脑与开放生态',
          detail: 'Antigravity ACP 快速大脑 · 本地鉴权 MCP 协议（6 项桌面工具）',
        },
      ],
    },
    download: {
      heading: '一分钟装好凌空，直接开始对话',
      subtitle: '面向所有 Windows 10 / 11 Antigravity 用户，下载安装包双击即可启用。',
      primaryCta: `下载 ${RELEASE_INFO.installerName}`,
      allReleasesLink: '查看 GitHub Releases 全部版本与校验和',
      specs: [
        { label: '安装包', value: `Windows 10 / 11 (x64) · ${RELEASE_INFO.installerSize}` },
        { label: '安装体验', value: '单用户免管理员安装，自动识别 Antigravity CLI' },
        { label: '内置组件', value: 'Skye 桌面端、skydive-mcp.exe 与 Antigravity 插件清单' },
        { label: 'SHA-256', value: RELEASE_INFO.sha256 },
      ],
      sourceHeading: '完全开源，也可从源码自行构建',
      sourceBody: '全部 Rust 后端、前端光球着色器与 MCP 桥接代码均以 MIT 协议公开在 GitHub。',
      githubLinkLabel: '访问 GitHub 开源仓库',
      copyCommandsLabel: '复制构建命令',
      copiedLabel: '已复制构建命令',
    },
    footer: {
      tagline: 'Windows 原生开源 AI 桌面伙伴',
      github: 'GitHub 仓库',
      releases: '版本发布',
      license: 'MIT 开源协议',
      copyright: '© 2026 凌空 Skye · Antigravity Skydive',
    },
  },
  en: {
    htmlLang: 'en',
    pageTitle: 'Skye | Native Open-Source AI Desktop Companion for Windows',
    skipToContent: 'Skip to main content',
    navAriaLabel: 'Primary',
    brandSub: '凌空',
    nav: {
      capabilities: 'Capabilities',
      architecture: 'Architecture',
      download: 'Download',
      github: 'GitHub',
      cta: 'Download',
    },
    langSwitchLabel: 'Switch interface language',
    hero: {
      title: 'Speak once. Your desktop moves with you.',
      subtitle:
        'Skye is an open-source native Windows AI companion uniting local voice wake, dual-layer screen perception, and a 1ms physical emergency stop.',
      cta: 'Download for Windows',
      metaLine: `Windows 10 / 11 (x64) · v${RELEASE_INFO.version} · ${RELEASE_INFO.installerSize} · MIT open source`,
      orbStageLabel: 'Interactive live WebGL2 liquid-silk Skye orb showcase',
      orbStateGroupLabel: 'Switch live Skye orb state',
      orbInteractHint: 'Move pointer to refract 3D silk ribbons, or click the orb for a voice pulse',
      pauseMotion: 'Pause motion',
      resumeMotion: 'Resume motion',
      orbStates: [
        {
          id: 'idle',
          label: 'Idle',
          headline: 'Zero-gravity breathing standby',
          detail: 'Low-power 30 FPS ambient breathing floating cleanly over light or dark wallpapers.',
        },
        {
          id: 'listening',
          label: 'Listening',
          headline: 'Real-time local voice resonance',
          detail: 'SenseVoice Small INT8 transcribes speech on-device without uploading raw microphone audio.',
        },
        {
          id: 'thinking',
          label: 'Thinking',
          headline: 'Screen-aware action planning',
          detail: 'Connects through Antigravity ACP to plan desktop steps directly against live window context.',
        },
        {
          id: 'acting',
          label: 'Acting',
          headline: 'Smooth Bezier control and guidance',
          detail: 'Drives natural pointer curves while a 144Hz capture-protected overlay highlights each target.',
        },
        {
          id: 'awaiting_confirm',
          label: 'Shield',
          headline: 'Local risk gate and 1ms hardware stop',
          detail: 'Blocks financial or destructive actions behind a local dialog; mouse move or double Esc halts in 1ms.',
        },
      ],
    },
    workbench: {
      heading: 'Four core capabilities engineered for real desktop control',
      subtitle: 'Built directly on Windows native primitives for low latency, clear visual feedback, and firm safety boundaries.',
      tablistLabel: 'Core capability switcher',
      tabs: [
        {
          id: 'voice',
          label: 'Far-field voice & flow',
          heading: 'Hands-free wake and continuous follow-up',
          description:
            'Runs SenseVoice Small INT8 locally with "sky" far-field wake, phonetic alias tolerance, and a 15-second continuous follow-up window, alongside customizable push-to-talk hotkeys.',
        },
        {
          id: 'vision',
          label: 'Dual-layer vision & control',
          heading: 'See every control clearly before acting',
          description:
            'Combines progressive Windows UI Automation trees with DPI-aware Set-of-Mark visual grounding, paired with smooth Bezier pointer trajectories and a 144Hz capture-protected guidance overlay.',
        },
        {
          id: 'safety',
          label: '1ms stop & local safety',
          heading: 'Interrupt anytime with hardware priority',
          description:
            'A low-level Win32 hook cancels automation in roughly 1 millisecond whenever you nudge the mouse or double-tap Esc. Financial, destructive, account, and security actions require local confirmation.',
        },
        {
          id: 'engine',
          label: 'Native Rust & MCP bridge',
          heading: 'Lightweight native core with open tools',
          description:
            'Built in Rust and Tauri v2 with warm Antigravity ACP sessions and a localhost-authenticated MCP server exposing six desktop perception, overlay, and automation tools.',
        },
      ],
      voiceDemo: {
        modeGroupLabel: 'Select voice workflow preview',
        modes: [
          {
            id: 'wake',
            label: 'Far-field wake',
            triggerText: '"sky, snap this window to the left half"',
            heardText: 'sky snap this window to the left half',
            resolvedText: 'Wake word matched · 15s hands-free follow-up window open',
            caption: 'Three-tier false-wake filtering keeps activation calm around background voices and speakers.',
            metricLabel: 'Follow-up window',
            metricValue: '15s hands-free',
          },
          {
            id: 'ptt',
            label: 'Push-to-talk',
            triggerText: 'Tap or hold Right Alt, stop speaking to dispatch',
            heardText: 'Add a quarterly total column to this sheet',
            resolvedText: '1.4s trailing silence detected · Dispatched immediately',
            caption: 'Bound to Right Alt out of the box and rebindable to any modifier combination in settings.',
            metricLabel: 'Silence stop',
            metricValue: '1.4s auto-release',
          },
          {
            id: 'correct',
            label: 'Screen correction',
            triggerText: 'Resolves spoken homophones against live on-screen labels',
            heardText: 'Open WeSin on desktop and message Alex',
            resolvedText: 'Matched against active UIA labels: Open WeChat and message Alex',
            caption: 'Uses visible window titles and UI elements to fix misheard app names with zero extra round trips.',
            metricLabel: 'Added network latency',
            metricValue: '0 ms local fix',
          },
        ],
        heardLabel: 'Local transcript',
        resolvedLabel: 'Resolved intent',
      },
      visionDemo: {
        layerGroupLabel: 'Choose perception layer',
        layers: [
          {
            id: 'uia',
            label: 'UIA tree',
            summary: 'Inspects native accessibility controls, focus state, and invoke patterns directly from Windows.',
          },
          {
            id: 'som',
            label: 'Set-of-Mark',
            summary: 'Overlays DPI-accurate visual anchors for custom-drawn apps where accessibility trees are sparse.',
          },
          {
            id: 'overlay',
            label: '144Hz overlay',
            summary: 'Click-through WDA_EXCLUDEFROMCAPTURE guidance highlights targets without polluting screenshots.',
          },
        ],
        targets: [
          {
            id: 'export',
            somIndex: '#01',
            title: 'Export report',
            uiaRole: 'Button · InvokePattern',
            pattern: 'Standard foreground window · verified focus',
            callout: 'Gliding along Bezier curve to click "Export report"',
            x: 10,
            y: 22,
            w: 36,
            h: 22,
          },
          {
            id: 'search',
            somIndex: '#02',
            title: 'Quick filter input',
            uiaRole: 'Edit · ValuePattern',
            pattern: 'Lossless Unicode clipboard text entry',
            callout: 'Focusing input and entering query cleanly',
            x: 52,
            y: 22,
            w: 38,
            h: 22,
          },
          {
            id: 'deploy',
            somIndex: '#03',
            title: 'Sync workspace settings',
            uiaRole: 'Button · TogglePattern',
            pattern: 'Per-step foreground focus check enabled',
            callout: 'Highlighting target step on 144Hz guidance layer',
            x: 24,
            y: 58,
            w: 52,
            h: 24,
          },
        ],
        inspectPrompt: 'Select any target below to inspect dual-layer grounding and cursor guidance',
        captureProtectedNote: 'Capture protection active (WDA_EXCLUDEFROMCAPTURE)',
      },
      safetyDemo: {
        modeGroupLabel: 'Interactive safety controls',
        triggerRiskLabel: 'Simulate high-risk action',
        triggerStopLabel: 'Trigger 1ms physical stop',
        resetLabel: 'Reset standby view',
        normalStatus: 'Local safety shield armed',
        normalDetail: 'Every pointer curve and keystroke is supervised by the low-level Win32 safety hook.',
        riskTitle: 'High-risk action intercepted locally',
        riskSummary: 'Requested action: "Confirm payment of $320.00 and submit transfer". Explicit approval required.',
        riskRule: 'Matched local policy: financial and payment protection',
        approveLabel: 'Allow once',
        rejectLabel: 'Block action',
        stoppedTitle: 'Physical emergency stop triggered',
        stoppedDetail: 'Mouse motion or double-Esc detected. Active input batch and queued steps were cleared immediately.',
        stoppedLatency: 'Win32 hook halt response ~1 ms',
        rejectedStatus: 'Blocked locally. Zero clicks were sent to the desktop.',
        approvedStatus: 'Single explicit approval recorded. Strict interception resumes automatically.',
      },
      engineDemo: {
        toolsGroupLabel: 'Inspect exposed MCP desktop tools',
        stackLabels: [
          'Tauri v2 + WebGL2 fluid orb',
          'Native Rust core · Antigravity ACP',
          'Localhost authenticated MCP server',
        ],
        tools: [
          {
            name: 'skydive_get_status',
            summary: 'Reads live agent state, active mode, mic mute state, and foreground UIPI elevation.',
            effect: 'Lets external agents check readiness and safety state before issuing commands.',
          },
          {
            name: 'skydive_observe_screen',
            summary: 'Captures monitor geometry, DPI scale, foreground metadata, UIA elements, and SoM view.',
            effect: 'Provides structured plus visual grounding so actions land accurately across displays.',
          },
          {
            name: 'skydive_draw_overlay',
            summary: 'Draws highlight boxes, directional arrows, and step callouts on the 144Hz overlay.',
            effect: 'Guides users visually without ever taking control of the cursor.',
          },
          {
            name: 'skydive_execute_batch',
            summary: 'Runs risk-checked mouse actions, hotkeys, and lossless Unicode text entry batches.',
            effect: 'Validates foreground focus before every step and pauses for local confirmation on risky actions.',
          },
          {
            name: 'skydive_clear_overlay',
            summary: 'Clears individual annotation IDs or resets the full guidance overlay.',
            effect: 'Restores an unobstructed desktop immediately once a task completes.',
          },
          {
            name: 'skydive_emergency_stop',
            summary: 'Halts any running input batch and flushes pending steps right away.',
            effect: 'Exposes a deterministic programmatic kill switch for external MCP workflows.',
          },
        ],
      },
    },
    craft: {
      heading: 'Built close to Windows, quiet in the background',
      subtitle: 'Engineered around low hardware footprint, strict local privacy, and zero-friction installation.',
      items: [
        {
          title: 'Local-first voice privacy',
          body: 'SenseVoice Small INT8 runs locally through ONNX Runtime. Wake detection and speech transcription stay on your Windows machine with zero raw audio uploads.',
        },
        {
          title: 'Low-power iGPU liquid orb',
          body: 'Pinned to low-power integrated graphics with adaptive frame pacing (60 FPS active, 30 FPS ambient idle, 18 FPS muted) so discrete GPUs stay asleep on hybrid laptops.',
        },
        {
          title: 'Zero-admin one-click setup',
          body: 'The per-user Windows NSIS installer requires no UAC elevation prompt and automatically discovers your installed Antigravity CLI across standard Windows locations.',
        },
        {
          title: 'Open MCP bridge and source code',
          body: 'Ships with both the Skye desktop app and skydive-mcp.exe under the MIT license, letting you audit every safety policy or wire desktop tools into custom agents.',
        },
      ],
      diagramLabel: 'Skye native Windows layered architecture',
      layers: [
        {
          title: 'Presentation surface',
          detail: 'Borderless WebGL2 liquid orb · 144Hz capture-protected overlay · Local risk dialog',
        },
        {
          title: 'Native Rust core',
          detail: 'skydive-vision · skydive-input · skydive-voice · skydive-brain',
        },
        {
          title: 'Windows OS primitives',
          detail: 'UI Automation · SendInput Bezier control · 1ms Win32 hook · WDA_EXCLUDEFROMCAPTURE',
        },
        {
          title: 'Brain and MCP bridge',
          detail: 'Antigravity ACP fast brain · Authenticated localhost MCP server (6 desktop tools)',
        },
      ],
    },
    download: {
      heading: 'Install Skye in a minute and start speaking',
      subtitle: 'Ready for Windows 10 and 11 Antigravity users. Download the installer and launch with a single click.',
      primaryCta: `Download ${RELEASE_INFO.installerName}`,
      allReleasesLink: 'View all GitHub Releases and checksums',
      specs: [
        { label: 'Package', value: `Windows 10 / 11 (x64) · ${RELEASE_INFO.installerSize}` },
        { label: 'Installer', value: 'Per-user NSIS setup, no admin UAC prompt, auto-detects Antigravity CLI' },
        { label: 'Bundled', value: 'Skye desktop app, skydive-mcp.exe, and Antigravity plugin manifest' },
        { label: 'SHA-256', value: RELEASE_INFO.sha256 },
      ],
      sourceHeading: 'Fully open source and buildable from scratch',
      sourceBody: 'Every Rust crate, the WebGL2 liquid-silk shader, and the MCP server bridge live publicly on GitHub under the MIT license.',
      githubLinkLabel: 'Browse source on GitHub',
      copyCommandsLabel: 'Copy build commands',
      copiedLabel: 'Build commands copied',
    },
    footer: {
      tagline: 'Native open-source AI desktop companion for Windows',
      github: 'GitHub',
      releases: 'Releases',
      license: 'MIT License',
      copyright: '© 2026 Skye (凌空) · Antigravity Skydive',
    },
  },
};

export const BUILD_COMMANDS = `git clone https://github.com/xiao346/antigravity-skydive.git
cd antigravity-skydive
pnpm --dir app install && pnpm --dir app build
cargo build --release --workspace`;
