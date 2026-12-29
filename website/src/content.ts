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
  installerSize: '4.62 MB',
  sha256: '3608c7a7cb4d5da4f47e6ca91bc1df9150a8e77ad18d5c3e5f819531a6bdbeb2',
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
    control: string;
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
  controlShowcase: {
    heading: string;
    subtitle: string;
    items: {
      prompt: string;
      title: string;
      description: string;
      steps: string[];
    }[];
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
      highlights: {
        metric: string;
        detail: string;
      }[];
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
    pageTitle: 'Skye | Windows 原生开源 AI 桌面伙伴',
    skipToContent: '跳到主要内容',
    navAriaLabel: '主导航',
    brandSub: '凌空',
    nav: {
      control: '真实操控',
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
        '喊一声 sky 开口说话，Skye 就能看懂屏幕，替你点击、输入、切换软件并完成跨应用操作，动鼠即可 1 毫秒随时叫停。',
      cta: '下载 Windows 安装包',
      metaLine: `支持 Antigravity & DeepSeek · Windows 10 / 11 (x64) · v${RELEASE_INFO.version} · ${RELEASE_INFO.installerSize} · MIT 开源`,
      orbStageLabel: 'Skye 实时 WebGL2 流体光球交互预览',
      orbStateGroupLabel: '切换 Skye 光球运行状态',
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
          detail: '支持 Antigravity 零密钥直连与 DeepSeek 密钥直连，即时结合前台窗口上下文规划动作。',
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
    controlShowcase: {
      heading: '像真人一样，替你接管整个桌面',
      subtitle:
        '不只是听懂对话，而是真正看懂 Windows 界面：跨软件多步连贯操作、顺滑拖拽与画图、无损中文键入、手把手屏幕指引，每一步都贴近真人手感。',
      items: [
        {
          prompt: '“sky，打开微信给置顶工作群发消息，说三点开会”',
          title: '跨应用多步连贯办完，做完自动复核',
          description:
            '一句话自动拆解为启动或切窗、识屏找控件、键入与发送，多步自动衔接；每步执行后自动核对画面是否生效，点偏或遇到弹窗挡路会自己微调重试。',
          steps: ['拉起窗口', '识屏定位', '无损键入', '视觉校验'],
        },
        {
          prompt: '“打开画图，在画布中间帮我画一个笑脸”',
          title: '贝塞尔顺滑控鼠、拖拽与连续画图',
          description:
            '告别僵硬瞬移点击：1.5 毫秒高精度贝塞尔拟人轨迹，支持窗口文件平滑拖拽、滚轮翻页，以及在画板和白板里多点连续落笔绘出完整图形。',
          steps: ['拟人轨迹', '平滑拖拽', '连续落笔', '焦点保护'],
        },
        {
          prompt: '“把网易云切成下一首，再关掉浏览器当前标签”',
          title: '无损中文输入、快捷键与定向媒体控制',
          description:
            '无视输入法中英文切换状态，直接无损写入长段中文；一句话触发组合快捷键，并可按指定软件精准控制 QQ 音乐、网易云或浏览器播放与音量。',
          steps: ['无损中文', '组合热键', '定向播控', '极速免抓屏'],
        },
        {
          prompt: '“教我怎么关掉这个通知，圈出来我自己点”',
          title: '能直接代劳，也能不动鼠标手把手教',
          description:
            '想省事就边想边动鼠标直接干完；想自己操作时，就在 144Hz 防截屏透明层上画高亮框、指引箭头和步骤序号，中途随时可插嘴改口或动鼠 1 毫秒抢回控制权。',
          steps: ['流式代劳 / 144Hz 标注', '随时插嘴打断', '1 ms 抢回鼠标'],
        },
      ],
    },
    workbench: {
      heading: '快、准、稳，把语音控电脑做到真正好用',
      subtitle: '围绕低延迟、高识别率、流式执行与硬件级安全反复打磨，说完立刻看到电脑动起来。',
      tablistLabel: '核心能力切换',
      tabs: [
        {
          id: 'voice',
          label: '高准确语音与纠偏',
          heading: '听得清、叫得醒、错字自动纠偏',
          description:
            '本地运行 SenseVoice Small INT8 语音引擎，远场喊 "sky" 配合百余组谐音容错轻松唤醒，说完自动结合当前屏幕纠正同音误听，不传录音也不拖慢速度。',
          highlights: [
            {
              metric: '50–115 ms 本地极速转写',
              detail: '离线完成中英混说识别，比传统大模型快数倍，敲键盘与杂音不误触。',
            },
            {
              metric: '100+ 谐音唤醒 · 三级防误触',
              detail: '远一点或带口音都能叫醒，平时聊天提到“开始、思考、skype 会议”不误醒。',
            },
            {
              metric: '0 ms 同音字屏幕自动纠偏',
              detail: '把“置顶”听成“自顶”或软件名听歪，直接对照屏幕控件与联系人秒级修正。',
            },
          ],
        },
        {
          id: 'vision',
          label: '低延迟极速操控',
          heading: '边想边做，毫秒级看懂屏幕直接上手',
          description:
            '打破“等模型全说完才开始点”的迟钝等待：安全动作支持流式逐条即刻执行，配合渐进式 UIA 控件树扫描与智能免截图路由，指令落地又快又准。',
          highlights: [
            {
              metric: '流式逐动作，边想边执行',
              detail: '大脑刚规划出第一步安全操作就立刻移动鼠标并执行，大幅压缩等待体感。',
            },
            {
              metric: '智能跳过冗余截图 · 双层精准定位',
              detail: '纯操作指令免截图直达；复杂界面融合 UIA 控件树与高 DPI SoM 标注，落点零漂移。',
            },
            {
              metric: '1.5 ms 精准调度 · 144Hz 防录屏引导',
              detail: '系统级高精度定时让贝塞尔控鼠顺滑跟手，高亮光轨自带防截屏保护不干扰下步识图。',
            },
          ],
        },
        {
          id: 'safety',
          label: '1 毫秒急停与风控',
          heading: '人类绝对优先，高危操作本地死守底线',
          description:
            '自动化再快，控制权也永远攥在你手里。底层硬件钩子实时监护每一次点击与输入，任何敏感动作都必须经过你本机亲自点头放行。',
          highlights: [
            {
              metric: '约 1 ms 物理急停熔断',
              detail: '轻轻一动鼠标或双击 Esc，Win32 底层钩子毫秒级清零动作队列，随时立刻接管。',
            },
            {
              metric: '本地高危风控强拦截',
              detail: '涉及转账、付款、删文件、账号密码与系统安全时本地弹窗把关，拒绝即零执行。',
            },
            {
              metric: '敏感窗口自动静默避让',
              detail: '识别到全屏游戏、银行密码框或管理员提权窗口时自动退让提示，绝不乱抢焦点。',
            },
          ],
        },
        {
          id: 'engine',
          label: '多大脑引擎与低耗底座',
          heading: '反重力与 DeepSeek 均可用，轻如无物的原生引擎',
          description:
            '用 Rust 与 Tauri v2 打造极简原生底座，同时原生适配 Antigravity 零密钥热会话与 DeepSeek Flash 接口（deepseek-flash），不装反重力也能填密钥直接用。',
          highlights: [
            {
              metric: 'Antigravity + DeepSeek 原生双适配',
              detail: '反重力用户零密钥直连（31 ms 热会话复用）；DeepSeek 用户填入 API Key 即可开箱语音控电脑。',
            },
            {
              metric: '4.62 MB 一键安装 · 核显低功耗',
              detail: '原生 Rust 极小体积，双显卡笔记本锁定核显驱动无框光球，待机自动降帧不醒独显。',
            },
            {
              metric: '内置本地鉴权 MCP 桌面桥接',
              detail: '原生开放 6 项桌面观测、叠层引导与安全操控工具，轻松接入外部智能体工作流。',
            },
          ],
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
            resolvedText: '命中唤醒词 · 自动保持 15 秒连续追问，不用再喊唤醒词',
            caption: '百余组中英日韩近似读音容错 + 三级防误唤醒过滤，远距离喊醒稳且不乱醒。',
            metricLabel: '本地识别耗时',
            metricValue: '50–115 ms · 15 秒连续对话',
          },
          {
            id: 'ptt',
            label: '快捷键说话',
            triggerText: '单击或按住右 Alt，说完自然停顿即发令',
            heardText: '给这个表格补充一列季度合计',
            resolvedText: '1.4 秒尾静音精准收束 · 立即转入流式执行',
            caption: '默认绑定右 Alt，支持自定义任意快捷键，不抢话、敲键盘不误触。',
            metricLabel: '收音停顿判定',
            metricValue: '1.4 秒自然停顿自动发送',
          },
          {
            id: 'correct',
            label: '同音语境纠偏',
            triggerText: '口语把“置顶”听成“自顶”时，零延迟按屏幕脑补纠偏',
            heardText: '把工作群自顶一下再发给李明',
            resolvedText: '对照当前屏幕按钮与联系人自动修正：置顶工作群并发送给李明',
            caption: '不传录音、不加词典延迟，大脑直接结合当前屏幕可见文字与控件辨出真意。',
            metricLabel: '额外纠偏延迟',
            metricValue: '0 ms · 无需上传音频',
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
          'Rust 原生核心 · Antigravity / DeepSeek',
          '本地鉴权 MCP 桌面桥接服务',
        ],
        tools: [
          {
            name: 'skydive_get_status',
            summary: '读取当前运行状态、工作模式、麦克风状态与权限提权信息。',
            effect: '让外部智能体准确感知 Skye 是否就绪或正处于急停状态。',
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
          body: 'Windows NSIS 安装包直接安装至当前用户目录，全程无需 UAC 管理员弹窗；装好自动探测 Antigravity 环境，也可在设置里一键切到 DeepSeek 填密钥即用。',
        },
        {
          title: '自带 MCP 桥接与开源透明',
          body: '安装包内置桌面端与 skydive-mcp.exe，配合 MIT 开源仓库与完整插件配置，你可以自由审查每一行风控规则或接入自己的工作流。',
        },
      ],
      diagramLabel: 'Skye Windows 原生分层架构示意',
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
          detail: 'Antigravity ACP / DeepSeek / 实时语音大脑 · 本地鉴权 MCP 协议（6 项桌面工具）',
        },
      ],
    },
    download: {
      heading: '一分钟装好 Skye，直接开始对话',
      subtitle: '面向所有 Windows 10 / 11 的 Antigravity 与 DeepSeek 用户，无需反重力也可填 DeepSeek 密钥即用。',
      primaryCta: `下载 ${RELEASE_INFO.installerName}`,
      allReleasesLink: '查看 GitHub Releases 全部版本与校验和',
      specs: [
        { label: '安装包', value: `Windows 10 / 11 (x64) · ${RELEASE_INFO.installerSize}` },
        { label: '大脑引擎', value: '支持 Antigravity 零密钥直连 & DeepSeek API Key 独立运行' },
        { label: '安装体验', value: '单用户免管理员安装，内置桌面端、MCP 与插件清单' },
        { label: 'SHA-256', value: RELEASE_INFO.sha256 },
      ],
      sourceHeading: '完全开源，也可从源码自行构建',
      sourceBody: '全部 Rust 后端、前端光球着色器与 MCP 桥接代码均以 MIT 协议公开在 GitHub。',
      githubLinkLabel: '访问 GitHub 开源仓库',
      copyCommandsLabel: '复制构建命令',
      copiedLabel: '已复制构建命令',
    },
    footer: {
      tagline: 'Windows 原生开源 AI 桌面伙伴 · 支持 Antigravity & DeepSeek',
      github: 'GitHub 仓库',
      releases: '版本发布',
      license: 'MIT 开源协议',
      copyright: '© 2026 Skye · Antigravity Skydive',
    },
  },
  en: {
    htmlLang: 'en',
    pageTitle: 'Skye | Native Open-Source AI Desktop Companion for Windows',
    skipToContent: 'Skip to main content',
    navAriaLabel: 'Primary',
    brandSub: '凌空',
    nav: {
      control: 'Control',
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
        'Say "sky" and speak naturally. Skye reads your Windows screen to click, type, and run apps for you, with a 1ms mouse-move stop anytime.',
      cta: 'Download for Windows',
      metaLine: `Works with Antigravity & DeepSeek · Windows 10 / 11 (x64) · v${RELEASE_INFO.version} · ${RELEASE_INFO.installerSize} · MIT open source`,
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
          detail: 'Supports both zero-key Antigravity ACP and native DeepSeek streaming against live window context.',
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
    controlShowcase: {
      heading: 'Real desktop control that feels human',
      subtitle:
        'More than voice chat. Skye reads live Windows apps to chain multi-step workflows, drag and draw along smooth curves, type lossless text, and guide you on screen.',
      items: [
        {
          prompt: '"sky, open WeChat and tell the pinned team chat the meeting moved to 3 PM"',
          title: 'Autonomous multi-app flows with self-check',
          description:
            'Turns one spoken sentence into launching apps, locating controls, typing, and sending across windows. Verifies visual change after each step and self-corrects if a click misses or a popup appears.',
          steps: ['Launch app', 'Ground UI', 'Type & send', 'Visual check'],
        },
        {
          prompt: '"Open Paint and sketch a smiley face in the center of the canvas"',
          title: 'Fluid Bezier cursor, drag, and canvas drawing',
          description:
            'No robotic teleporting clicks. Driven by 1.5 ms high-resolution Windows timing for human-smooth pointer glides, file and window dragging, scrolling, and multi-point continuous canvas strokes.',
          steps: ['Bezier glide', 'Smooth drag', 'Multi-point draw', 'Focus guard'],
        },
        {
          prompt: '"Skip to the next track in NetEase Music and close this browser tab"',
          title: 'Lossless typing, hotkeys, and targeted media control',
          description:
            'Types long Chinese and English text cleanly without IME corruption, triggers instant system shortcuts without redundant screenshots, and targets specific players like QQ Music, NetEase, or browsers.',
          steps: ['Lossless text', 'Hotkeys', 'App-level SMTC', 'Zero-capture fast path'],
        },
        {
          prompt: '"Show me where to turn off this notification so I can click it myself"',
          title: 'Acts directly, or teaches hands-off on screen',
          description:
            'Executes verified steps while still thinking, or keeps hands off your mouse and draws 144Hz capture-protected boxes, arrows, and numbered callouts. Interrupt mid-sentence or nudge the mouse to stop in 1 ms.',
          steps: ['Act / 144Hz guide', 'Voice barge-in', '1 ms mouse takeover'],
        },
      ],
    },
    workbench: {
      heading: 'Fast, accurate, and built for real voice control',
      subtitle: 'Engineered around low latency, sharp local speech accuracy, streaming execution, and hardware-level safety so every spoken command acts immediately.',
      tablistLabel: 'Core capability switcher',
      tabs: [
        {
          id: 'voice',
          label: 'Sharp local voice',
          heading: 'Hears clearly, wakes reliably, fixes misheard words',
          description:
            'Local SenseVoice Small INT8 pairs far-field "sky" wake detection and 100+ phonetic aliases with zero-latency screen-context correction, keeping every voice command sharp without uploading audio.',
          highlights: [
            {
              metric: '50–115 ms local transcription',
              detail: 'Fast bilingual on-device speech recognition with keyboard and ambient noise rejection.',
            },
            {
              metric: '100+ phonetic aliases · 3-tier guard',
              detail: 'Wakes reliably from across the desk while blocking everyday false triggers.',
            },
            {
              metric: '0 ms screen-aware self-correction',
              detail: 'Resolves homophones and app names against live on-screen labels with zero added latency.',
            },
          ],
        },
        {
          id: 'vision',
          label: 'Low-latency execution',
          heading: 'Starts moving before the reply finishes',
          description:
            'Safe desktop actions stream and execute step by step the moment they are planned, backed by progressive Windows UIA inspection, smart screenshot skipping, and high-DPI visual grounding.',
          highlights: [
            {
              metric: 'Streaming step-by-step execution',
              detail: 'Executes verified safe actions immediately as they arrive instead of waiting for full replies.',
            },
            {
              metric: 'Smart screenshot skip · Dual grounding',
              detail: 'Skips unnecessary captures on pure commands and blends UIA trees with Set-of-Mark on custom UIs.',
            },
            {
              metric: '1.5 ms timer precision · 144Hz overlay',
              detail: 'High-resolution Windows timing keeps Bezier motion fluid beneath a capture-protected guide layer.',
            },
          ],
        },
        {
          id: 'safety',
          label: '1ms hardware safety',
          heading: 'Human override first, local gate on every risk',
          description:
            'Speed never outruns control. A low-level Win32 hook supervises every click and keystroke, and any sensitive action pauses behind a mandatory local confirmation dialog.',
          highlights: [
            {
              metric: '~1 ms physical emergency stop',
              detail: 'Move the mouse or double-tap Esc to cancel active batches and flush queued steps immediately.',
            },
            {
              metric: 'Local high-risk confirmation gate',
              detail: 'Transfers, deletions, account edits, and security actions require explicit local approval.',
            },
            {
              metric: 'Protected-window auto yield',
              detail: 'Steps back calmly on fullscreen games, password prompts, and elevated admin windows.',
            },
          ],
        },
        {
          id: 'engine',
          label: 'Multi-brain & MCP',
          heading: 'Works for Antigravity and DeepSeek users alike',
          description:
            'Built in Rust and Tauri v2 with both zero-key Antigravity ACP warm sessions and native DeepSeek Flash streaming (deepseek-flash) so Windows users without Antigravity can start right away with a DeepSeek API key.',
          highlights: [
            {
              metric: 'Antigravity + DeepSeek native support',
              detail: 'Zero-key 31 ms warm sessions for Antigravity, or paste a DeepSeek API key in Settings with no CLI required.',
            },
            {
              metric: '4.62 MB installer · Low-power iGPU',
              detail: 'Lightweight native Rust core with adaptive orb frame pacing that keeps discrete GPUs asleep.',
            },
            {
              metric: '6 authenticated MCP desktop tools',
              detail: 'Exposes perception, guidance overlay, safe execution, and emergency stop over localhost IPC.',
            },
          ],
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
            caption: '100+ multi-language phonetic aliases with three-tier false-wake guards keep activation accurate and calm.',
            metricLabel: 'Local recognition',
            metricValue: '50–115 ms · 15s follow-up',
          },
          {
            id: 'ptt',
            label: 'Push-to-talk',
            triggerText: 'Tap or hold Right Alt, stop speaking to dispatch',
            heardText: 'Add a quarterly total column to this sheet',
            resolvedText: '1.4s trailing silence detected · Streaming execution started',
            caption: 'Bound to Right Alt out of the box and rebindable in settings without cutting you off mid-sentence.',
            metricLabel: 'Silence stop',
            metricValue: '1.4s natural auto-release',
          },
          {
            id: 'correct',
            label: 'Screen correction',
            triggerText: 'Resolves spoken homophones against live on-screen labels',
            heardText: 'Open WeSin on desktop and message Alex',
            resolvedText: 'Matched against active UIA labels: Open WeChat and message Alex',
            caption: 'Uses visible window titles and UI elements to fix misheard app names with zero extra audio upload.',
            metricLabel: 'Added latency',
            metricValue: '0 ms · zero audio upload',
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
          'Native Rust core · Antigravity / DeepSeek',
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
          body: 'The per-user Windows NSIS installer requires no UAC prompt. It auto-detects Antigravity when installed, or lets you switch straight to DeepSeek in Settings with your API key.',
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
          title: 'Multi-brain and MCP bridge',
          detail: 'Antigravity ACP / DeepSeek / Realtime voice · Authenticated localhost MCP server (6 desktop tools)',
        },
      ],
    },
    download: {
      heading: 'Install Skye in a minute and start speaking',
      subtitle: 'Built for both Antigravity and DeepSeek users on Windows 10 and 11. Install once and start talking.',
      primaryCta: `Download ${RELEASE_INFO.installerName}`,
      allReleasesLink: 'View all GitHub Releases and checksums',
      specs: [
        { label: 'Package', value: `Windows 10 / 11 (x64) · ${RELEASE_INFO.installerSize}` },
        { label: 'Brains', value: 'Zero-key Antigravity ACP & standalone DeepSeek API Key support' },
        { label: 'Installer', value: 'Per-user NSIS (no UAC), bundling Skye app, skydive-mcp.exe & plugin' },
        { label: 'SHA-256', value: RELEASE_INFO.sha256 },
      ],
      sourceHeading: 'Fully open source and buildable from scratch',
      sourceBody: 'Every Rust crate, the WebGL2 liquid-silk shader, and the MCP server bridge live publicly on GitHub under the MIT license.',
      githubLinkLabel: 'Browse source on GitHub',
      copyCommandsLabel: 'Copy build commands',
      copiedLabel: 'Build commands copied',
    },
    footer: {
      tagline: 'Native open-source AI desktop companion for Windows · Antigravity & DeepSeek',
      github: 'GitHub',
      releases: 'Releases',
      license: 'MIT License',
      copyright: '© 2026 Skye · Antigravity Skydive',
    },
  },
};

export const BUILD_COMMANDS = `git clone https://github.com/xiao346/antigravity-skydive.git
cd antigravity-skydive
pnpm --dir app install && pnpm --dir app build
cargo build --release --workspace`;
