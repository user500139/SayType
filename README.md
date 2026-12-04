# SayType

**声写 · SayType** — 按住说话，松开成文。

SayType 是面向 macOS 和 Windows 的 Rust 命令行语音输入工具。把光标放在正在使用的编辑器、浏览器或聊天窗口中，按住全局快捷键说话，松开后，SayType 将识别出的文字插入光标处。默认使用科大讯飞的流式语音听写 API 识别普通话，也可以切换到自定义 HTTP 服务、本地可执行程序或支持音频输入的 LLM。

支持两种独立快捷键：**转写**保留原语言，**转译**在识别后翻译成目标语言，默认英文。翻译可独立选择 HTTP、文本 LLM 或本地命令。已有配置保持原行为；增加 `"translation": {}` 即可启用默认转译。[转译配置与独立插件协议](docs/转译.md)

## 使用预编译发行包

从 [GitHub Releases](https://github.com/user500139/SayType/releases) 的 **Assets** 下载对应系统的 ZIP。首次安装、配置识别器和试用听写的操作见[中文使用说明](docs/使用说明.md)。

macOS 用户选择 `macos-universal.zip` 结尾的压缩包，同一个文件支持 Apple 芯片和 Intel。Windows 10/11 x64 用户选择 `windows-x64.zip` 结尾的压缩包。完整解压到准备长期存放的文件夹，运行时无需安装 Rust。

| 操作 | macOS | Windows |
| --- | --- | --- |
| 首次配置讯飞 | 双击 `Configure-Xfyun.command` | 双击 `Configure-Xfyun.cmd` |
| 开始听写 | 双击 `Start.command` | 双击 `Start.cmd` |

首次配置会打开当前用户的凭据文件，填入自己应用的 APPID、APIKey、APISecret 并保存。已有凭据可直接启动。使用其他识别器时，修改解压目录内的 `config.json`，设置相应插件及凭据即可。

启动后保留终端窗口，切到目标输入框，按住 `Ctrl+Shift+Space` 说话，松开后等待文字写入。回到启动窗口按 `Ctrl+C` 可退出。

## 自动发布

维护者将 `Cargo.toml` 的 `package.version` 更新为本次版本，并运行 `cargo update --workspace` 同步 `Cargo.lock`。把版本改动提交到 `main`，在该提交上创建并推送同名的 `v` 前缀标签。例如，发布 `0.3.0` 时运行：

```sh
git tag v0.3.0
git push origin v0.3.0
```

GitHub Actions 校验标签与包版本，运行测试，构建 macOS 通用包和 Windows x64 包，并分别解压运行程序检查版本。两端均通过后，流程把两个 ZIP 附到该标签的 GitHub Release。带预发布标记的版本（如 `v0.3.0-beta.1`）在 GitHub 标为预发布。

在 [Release 工作流](https://github.com/user500139/SayType/actions/workflows/release.yml) 的 **Run workflow** 可以手动试跑，在运行结果的 **Artifacts → release-zips** 下载两个测试包。合入 `main` 的发布流程或打包脚本改动也会触发试跑。标签发布中断时，可在原运行页面点 **Re-run failed jobs** 继续。

## 从源码构建与启动

macOS 需要 Rust 和 Xcode Command Line Tools。Windows 源码构建推荐使用 Rust 的 MSVC 工具链、Visual Studio C++ Build Tools 和 Windows SDK。在项目目录编译发行版本。

```sh
cargo build --release --locked
```

| 系统 | 启动命令 | 运行日志 |
| --- | --- | --- |
| macOS | `./target/release/say-type --config config.example.json` | `~/Library/Logs/SayType/say-type.log` |
| Windows（PowerShell） | `.\target\release\say-type.exe --config config.example.json` | `%LOCALAPPDATA%\SayType\logs\say-type.log` |

[示例配置](config.example.json)只需填写快捷键，省略 `transcription` 时会使用讯飞。首次使用需在本机配置下方三项凭据。仅调试快捷键、麦克风和浮层时，可以显式设置 `"transcription": null`，松开后丢弃本次音频。

直接运行源码构建的 `say-type` 会加载当前用户的默认配置。macOS 使用 `~/Library/Application Support/SayType/config.json`，Windows 使用 `%LOCALAPPDATA%\SayType\config.json`。传入 `--config` 可指定本次使用的配置文件。

## 默认识别器 · 科大讯飞

在讯飞开放平台为应用开通「语音听写（流式版）」，将控制台提供的三个值写入**当前用户的凭据文件**。macOS 使用 `~/Library/Application Support/SayType/xfyun.json`，建议文件权限为 `0600`。Windows 使用 `%LOCALAPPDATA%\SayType\xfyun.json`。凭据在听写时读取，修改后下一次听写即生效。

```json
{
  "app_id": "<APPID>",
  "api_key": "<APIKey>",
  "api_secret": "<APISecret>"
}
```

松开快捷键后，SayType 将录音转换为原始 PCM，通过加密 WebSocket 按约 40 毫秒一帧发送，收齐最终文本和动态修正后一次写入输入框。上传按音频时长推进，因此较长的听写在松开后也需要相应的等待时间。讯飞单连接上限为 60 秒，SayType 会将长录音分段识别并合并文本，各段分别调用服务。可在运行日志中查看握手状态码或识别错误码。[讯飞流式语音听写文档](https://www.xfyun.cn/doc/asr/voicedictation/API.html)

## 使用流程

1. 编辑 JSON 配置，设置快捷键并选定识别插件。运行上面的启动命令，将 `--config` 指向自己的 JSON 文件。SayType 校验配置、注册快捷键后进入就绪状态，静默等待按键。
2. 切到目标输入框，按住快捷键。SayType 记住当前获得键盘焦点的控件，启动系统默认麦克风。麦克风开始采集后，在**输入框所在屏幕的底部居中**显示录音浮层。浮层采用微信按住说话时那样的音量条，轻声时小幅起伏，大声时跳得更高，停顿时平滑回落。鼠标点击可穿过浮层，浮层的显示和收起都保留当前输入焦点。长按只产生一段录音。
3. 松开快捷键时，录音结束，底部浮层在原位置切换为加载动画和「正在转写…」，SayType 将整段音频交给选定的插件。提示持续显示到转写结束，成功、空结果或失败都会收起；若录音意外中断或未配置识别插件，浮层也会关闭。
4. 结果始终交给按下快捷键时记住的原输入框。转写期间可以切换输入框或应用；原控件支持后台写入时，SayType 直接回填，保留你当前的焦点。仍在原输入框时使用当前光标或选区；切走后优先保留原控件的插入位置，控件丢失选区时使用录音开始时保存的选区和文本校验。原控件已关闭、不可编辑、不支持后台写入，或无法确认插入位置时，文字保存为日志目录下 `recovered/` 中的独立 UTF-8 文件，并记录原因和文件路径。

CLI 在终端中全程静默。就绪、录音开始与结束、识别和写入的状态变化，以及错误原因，统一写入运行日志文件。首版一次处理一段听写，识别期间再次按键时，SayType 继续处理当前听写，并在日志中记录忙碌状态。回到终端按 `Ctrl+C` 退出。修改配置后重新启动即可生效。

运行日志和 `recovered/` 中的恢复文字默认保留 7 天。程序启动时清理，常驻期间每天清理一次。运行日志另设 10 MiB 总量上限，详细规则见[查看日志和找回文字](docs/使用说明.md#查看日志和找回文字)。

在 macOS 的 Google Chrome 中，打开「显示 → 开发者 → 允许 Apple 事件中的 JavaScript」，并在系统提示时允许启动 SayType 的程序自动化控制 Chrome。此后转写或转译期间切走，SayType 可通过 Apple Events 写回原标签页的原输入框及选区，无需安装扩展。若页面已刷新、原框被替换、原稿有变动或编辑器未保留文字，结果进入 `recovered/`。[Chrome 实测与此前的微信异常记录](docs/后台回填问题排查.md)

## 用小米 MiMo 听写（OpenRouter）

SayType 的 `llm` 插件可以直接调用 MiMo，无需安装 Python 或启动 LocalGPT。松开快捷键后，SayType 将整段录音和转写指令发给 OpenRouter，由其路由到 `xiaomi/mimo-v2.6-flash` 的服务方，费用计入所用密钥对应的 OpenRouter 账号。[模型与价格](https://openrouter.ai/xiaomi/mimo-v2.6-flash)

1. 将 OpenRouter API Key 单独存到当前用户的密钥文件。macOS 默认路径是 `~/Library/Application Support/LocalGPT/openrouter-api-key`，Windows 默认路径是 `%LOCALAPPDATA%\LocalGPT\openrouter-api-key`。文件中只填密钥，macOS 上可将权限设为 `0600`。
2. 在自己的配置文件中，将下方对象加入 `transcription.providers`，并将 `transcription.active` 设为 `openrouter-mimo`。完整示例还包含本机 GPT 和讯飞，示例当前选中本机 GPT。[识别器配置示例](plugins/local-gpt-audio.example.json)
3. 使用这份配置重启 SayType，按住快捷键说话，松开后等待文字写入。

```json
{
  "openrouter-mimo": {
    "type": "llm",
    "url": "https://openrouter.ai/api/v1/chat/completions",
    "model": "xiaomi/mimo-v2.6-flash"
  }
}
```

上面的 OpenRouter 地址会读取第一步中的默认密钥文件。若密钥存放在别处，可在该条目中增加 `key_file`。绝对路径直接指向文件，相对路径以当前加载的配置文件所在目录为准。例如，使用 SayType 的用户默认配置时，`"key_file": "../LocalGPT/openrouter-api-key"` 指向同一用户的 LocalGPT 目录。

## 用 GPT 听写（可选 Python 插件）

松开快捷键后，插件把完整 WAV 和转写指令交给本机 LocalGPT 服务。服务将录音发送到 OpenAI 的 `gpt-audio-1.5`，模型直接听取音频并返回文字。调用按 OpenAI Platform API 计费。[音频聊天接口](https://developers.openai.com/api/docs/guides/audio-chat-completions)

1. 准备 Python 3，启动支持音频的本机 LocalGPT 服务，地址为 `http://127.0.0.1:18765/v1`。插件从当前用户的 LocalGPT 目录读取本机访问令牌 `api-token`，OpenAI Platform Key 由服务管理。macOS 的 LocalGPT 目录是 `~/Library/Application Support/LocalGPT`，Windows 的约定目录是 `%LOCALAPPDATA%\LocalGPT`。
2. 在仓库根目录运行 `./target/release/say-type --config plugins/local-gpt-audio.example.json` 即可选择 GPT。也可以将示例保存为自己的默认配置，将 `program` 和 `args` 中的脚本路径改成绝对路径。Windows 可将 `program` 设为实际的 `python.exe` 路径。[识别器配置示例](plugins/local-gpt-audio.example.json) · [插件源码](plugins/local_gpt_audio.py)
3. 将 `transcription.active` 改为 `xfyun` 并重启即可切回讯飞。每次听写只调用选中的识别器。

单次录音可传约 24 MiB WAV（按 SayType 的格式约 13 分钟），插件等待本地服务响应的超时为 50 秒。日志若提示“OpenAI API 项目余额已用完”，需要为该 Platform 项目补充 API 额度，或切换到讯飞。

## JSON 配置

内置识别器为讯飞（`xfyun`）。可扩展的插件有三类：`http`、`command` 和 `llm`。在 `providers` 中为每个实例取名，再把名字填入 `active`。下面的配置选中自定义 HTTP 服务。端口、程序名和模型路径需替换为实际值。

```json
{
  "hotkey": "Ctrl+Shift+Space",
  "transcription": {
    "active": "api",
    "providers": {
      "xfyun": { "type": "xfyun" },
      "api": {
        "type": "http",
        "url": "http://127.0.0.1:8080/transcribe"
      },
      "openrouter-mimo": {
        "type": "llm",
        "url": "https://openrouter.ai/api/v1/chat/completions",
        "model": "xiaomi/mimo-v2.6-flash"
      },
      "local": {
        "type": "command",
        "program": "my-transcriber",
        "args": ["--model", "models/zh"]
      }
    }
  }
}
```

- 配置 **HTTP 服务**时，`url` 可以指向远端 HTTPS API，也可以指向本机已启动的 HTTP 服务。使用 Bearer 鉴权时，可在该插件的配置中加入 `"token_env": "SAYTYPE_API_TOKEN"`，由 SayType 从指定环境变量读取令牌。
- 配置**本地程序**时，`program` 填写可执行文件路径或能从 `PATH` 找到的命令名，`args` 按顺序传参。SayType 在当前工作目录直接启动程序，通过标准输入、标准输出交换数据。
- 配置 **LLM** 时，`url` 填写支持音频输入的 OpenAI 兼容 Chat Completions 完整端点，远端服务使用 HTTPS，本机回环地址也可使用 HTTP。`model` 填写该服务的音频模型 ID。若端点要求 Bearer 鉴权，使用 `key_file` 指定存放令牌的文本文件。只有上文所列的 OpenRouter 端点会自动查找其默认密钥，其他端点省略 `key_file` 时发送无鉴权请求。
- 启动时，若 JSON 无效、`active` 指向未定义插件、当前插件缺少必要配置或快捷键注册失败，CLI 将具体原因写入运行日志并以非零退出码结束。

## 语音识别插件协议 v1

一次请求对应一次完整听写。SayType 负责把麦克风采样转换为 **WAV（RIFF/WAVE，单声道、16 kHz、16 位有符号小端 PCM）**。`http` 和 `command` 插件按下表收发数据，第三方可以用任意语言实现。

| 协议项 | HTTP API | 本地程序 |
| --- | --- | --- |
| 传入音频 | 向配置的 URL 发送 `POST`，`Content-Type: audio/wav`，请求体为完整 WAV 文件 | 每次听写启动一次进程，将完整 WAV 写入标准输入后关闭输入流 |
| 返回文本 | 返回 HTTP `200`，`Content-Type: application/json`，响应体为 UTF-8 JSON | 退出码为 `0`，标准输出为一个 UTF-8 JSON 对象 |
| 报告失败 | 返回 `4xx` 或 `5xx`，响应体形如 `{"error":"识别服务暂不可用"}` | 返回非零退出码，将原因写到插件进程的标准错误。SayType 捕获该输出并写入运行日志 |

例如，识别到一句话时，两种插件都返回以下内容。

```json
{"text": "明天下午三点开会。"}
```

`text` 是必需的字符串字段。空字符串表示没有识别到语音，本次跳过写入。自定义 HTTP 或本地命令插件调用超过 60 秒、进程失败或成功响应格式错误时，CLI 将原因写入运行日志并恢复就绪。已有 API 或本地模型若采用其他输入输出格式，可用一个适配程序完成转换。

`llm` 使用 Chat Completions 协议。SayType 用 `application/json` 向配置的端点发送模型 ID 和一条用户消息，消息中含 `input_audio`（WAV 的 Base64 编码）及转写指令。请求指定文字输出，并按录音时长设置 `max_tokens`。使用 MiMo 时会另外发送 `"reasoning": {"enabled": false}`。服务正常完成后，SayType 从 `choices[0].message.content` 取出转写文本，空文本跳过写入。使用远端端点时，该服务会收到完整录音。

## 语音转译

在配置最外层加入 `"translation": {"hotkey": "Ctrl+Shift+T", "target_language": "en"}`，保存并重启。转译键默认 **Ctrl+Shift+T**，目标语言省略时也为 **英文**。松键后先显示「正在转写…」，再显示「正在翻译…」，最终只把译文写回原输入框。翻译失败时将原文保存到恢复文件。

默认使用本地 OpenRouter Key 调用低价文本模型 `upstage/solar-mini-4-5`；2026-12-02 核实价格为每百万输入 token $0.01、输出 token $0.04，语音识别阶段仍独立计费。示例另保留免费模型选项，免费端点实测遇到共享额度限流，故未作为默认。[当前模型价格](https://openrouter.ai/upstage/solar-mini-4-5)

[完整配置示例](translation.example.json)包含 `http`、`llm`、`command` 三种翻译实现。[转译说明](docs/转译.md)提供密钥路径、目标语言配置、独立 JSON 协议及本地 Argos 翻译示例。

## 模块与平台适配

一次听写从全局快捷键开始。`app` 把按下、松开事件交给 `Session`。按下时，会话启动录音并记住目标输入框；松开后，把 WAV 交给识别器。转译模式会把识别出的文字交给翻译器。两种模式都向最初捕获的目标写入，写入未确认时由会话保存恢复文本。

| 改动涉及的行为 | 代码入口与职责 |
| --- | --- |
| 启动与快捷键 | [main.rs](src/main.rs) 处理 CLI 参数和退出码。[app.rs](src/app.rs) 组装桌面、快捷键和会话，运行系统事件循环。[shortcut.rs](src/shortcut.rs) 将系统按键转换为转写或转译的按下、松开事件。 |
| 听写流程与恢复 | [session.rs](src/session.rs) 管理录音、识别、翻译、写入的顺序，决定何时保留原文或译文。它通过 `Desktop` 操作当前平台。[storage.rs](src/storage.rs) 负责运行日志、恢复文件、用户目录和快捷键锁。 |
| 配置 | [config.rs](src/config.rs) 读取配置，检查两种模式能否一起启用。[config/](src/config/) 分别解析两条链路选中的插件，保留旧配置的默认值。 |
| 麦克风与音频格式 | [audio.rs](src/audio.rs) 管理设备线程和录音生命周期。[capture.rs](src/audio/capture.rs) 负责混音、重采样、音量与 WAV 编码；[wav.rs](src/audio/wav.rs) 校验并读取 WAV。 |
| 识别与翻译 | [transcription.rs](src/transcription.rs) 接收 WAV，内置[讯飞适配器](src/transcription/xfyun/mod.rs)。[translation.rs](src/translation.rs) 接收文字与语言配置。两者复用 [plugins/](src/plugins/) 下的 HTTP 连接配置、LLM 客户端和本地命令执行器，各自定义 HTTP 请求和响应规则。 |
| 平台输入与浮层 | [Windows](src/platform/windows.rs) 下的 `target` 定位输入框，`insertion` 选择写入方式，`clipboard` 保护剪贴板，`overlay` 绘制浮层。[macOS Rust 接口](src/platform/macos.rs) 调用 [Objective-C 实现](native/macos/) 中的运行循环、文字写入与浮层；`chrome_editor.m` 和 `chrome_editor.js` 负责 Chrome 页面定位与后台编辑。 |

仓库根目录的 [plugins/](plugins/) 放供用户配置的 Python 插件示例，按标准输入输出协议作为独立进程运行。Rust 模块的测试靠近对应实现；[CLI 集成测试](tests/cli.rs) 从可执行文件入口验证配置与日志。[packaging/](packaging/) 收集二进制、示例配置、插件和许可证，供 [Release 工作流](.github/workflows/release.yml) 打包发布。

桌面写入保留各平台的约束。macOS 通过辅助功能接口记住原控件并读回结果。Windows 可按原生编辑框句柄定向写入；其他后台控件通过 UI Automation 的文本选区和值接口回填。模拟按键前会再次检查焦点，临时使用剪贴板时会检查用户是否已复制新内容。

macOS 的目标包含 Intel 和 Apple 芯片，最低系统版本需结合录音等依赖及实机验证确定。macOS 录音需要麦克风授权，跨应用定位和写入需要辅助功能授权。首次按键如出现授权提示，完成授权后松开并重新按住快捷键。Windows 录音受麦克风隐私设置控制，普通权限进程向管理员窗口模拟输入会受系统限制。[Apple 麦克风授权](https://developer.apple.com/documentation/bundleresources/requesting-authorization-for-media-capture-on-macos) · [Apple 辅助功能授权](https://support.apple.com/guide/mac-help/mh43185/mac) · [Windows 输入权限限制](https://learn.microsoft.com/windows/win32/api/winuser/nf-winuser-sendinput)

## 自测

`cargo test --locked` 运行合成音频、讯飞鉴权与 WebSocket 回环、插件、听写流程和 CLI 静默模式测试。默认测试使用模拟音频。验证真实麦克风时，先授权，再运行 `cargo test --locked default_microphone_smoke -- --ignored`，短暂采样仅用于在内存中核验 WAV 格式。

macOS 另提供 AppKit 集成测试，验证选区替换、并发复制和录音浮层；有辅助功能权限时，额外启动独立后台进程，验证文本区和单行输入框的回填、焦点保留、延迟写入、接口成功却丢弃写入及原控件关闭后的拒绝写入。编译命令见 [native/macos.tests.m](native/macos.tests.m)。另有[真实 Chrome 集成测试](native/macos.chrome.tests.m)，编译运行命令见文件头，运行时会创建临时测试窗口并切换前台应用。桌面验收可在原输入框 A 开始听写，转写期间切到 B 或其他应用，确认文字写回 A，B 的内容和当前焦点不变；再关闭 A，检查日志中记录的恢复文件。

macOS 写入后会读回完整文本，只有与预期结果一致才确认成功。部分网页编辑器在后台可能接受辅助功能请求却不修改内容；这种情况会记录失败并保存恢复文件，不自动重复粘贴。粘贴超时未确认时，也不会立刻恢复旧剪贴板，以免延迟到达的粘贴读到旧内容；如果期间没有其他复制操作，剪贴板会保留本次转写结果。正常写入成功后仍恢复原剪贴板。

Windows 的桌面集成测试可在独立测试桌面运行。`cargo test --locked isolated_focus_switch_writes_original_edit_in_same_window -- --ignored` 验证切到第二个输入框后，文字仍写入第一个输入框，并保留第二个输入框的内容和焦点。`cargo test --locked isolated_native_paste_replaces_selection_and_preserves_new_copy -- --ignored` 使用该桌面的剪贴板验证中文选区替换与恢复，请使用空的测试剪贴板。
