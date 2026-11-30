# SayType

**声写 · SayType** — 按住说话，松开成文。

SayType 是面向 macOS 和 Windows 的 Rust 命令行语音输入工具。把光标放在正在使用的编辑器、浏览器或聊天窗口中，按住全局快捷键说话，松开后，SayType 将识别出的文字插入光标处。默认使用科大讯飞的流式语音听写 API 识别普通话，也可以切换到自定义 HTTP 服务或本地可执行程序。

## 使用预编译发行包

macOS 用户选择 `macos-universal.zip` 结尾的压缩包，同一个文件支持 Apple 芯片和 Intel。Windows 10/11 x64 用户选择 `windows-x64.zip` 结尾的压缩包。完整解压到准备长期存放的文件夹，运行时无需安装 Rust。

| 操作 | macOS | Windows |
| --- | --- | --- |
| 首次配置讯飞 | 双击 `Configure-Xfyun.command` | 双击 `Configure-Xfyun.cmd` |
| 开始听写 | 双击 `Start.command` | 双击 `Start.cmd` |

首次配置会打开当前用户的凭据文件，填入自己应用的 APPID、APIKey、APISecret 并保存。已有凭据可直接启动。使用自定义服务或本地插件时，直接修改解压目录内的 `config.json` 即可。

启动后保留终端窗口，切到目标输入框，按住 `Ctrl+Shift+Space` 说话，松开后等待文字写入。回到启动窗口按 `Ctrl+C` 可退出。包内的《使用说明.txt》提供系统授权步骤和运行日志位置。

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
3. 松开快捷键时，录音结束，浮层立即消失。SayType 随后将整段音频交给选定的插件。若录音意外中断，浮层也随即关闭。
4. 写入前再次核对焦点。如果仍是原可编辑控件，就在当前光标处插入，已有选区时替换选区。如果焦点已变、无法确认目标或已知写入受阻，SayType 将文字保存为日志目录下 `recovered/` 中的独立 UTF-8 文本文件，并把原因和文件路径记入日志。

CLI 在终端中全程静默。就绪、录音开始与结束、识别和写入的状态变化，以及错误原因，统一写入运行日志文件。首版一次处理一段听写，识别期间再次按键时，SayType 继续处理当前听写，并在日志中记录忙碌状态。回到终端按 `Ctrl+C` 退出。修改配置后重新启动即可生效。

## JSON 配置

下面的配置展示如何覆盖默认识别器。`active` 填写本次使用的插件名，填 `local` 使用本地程序，填 `xfyun` 使用内置讯飞识别器。端口、程序名和模型路径均为示例，需要替换为实际值。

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
- 启动时，若 JSON 无效、`active` 指向未定义插件、当前插件缺少必要配置或快捷键注册失败，CLI 将具体原因写入运行日志并以非零退出码结束。

## 语音识别插件协议 v1

一次请求对应一次完整听写。SayType 负责把麦克风采样转换为 **WAV（RIFF/WAVE，单声道、16 kHz、16 位有符号小端 PCM）**。两种接入方式使用相同的音频字节和结果结构，第三方可以用任意语言实现。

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

## 模块与平台适配

| 模块 | 职责与首版选型 |
| --- | --- |
| 配置与 CLI | 读取 JSON，校验快捷键和插件配置，管理一次听写从录音到写入的状态 |
| 快捷键与录音 | 用 Rust 的 `global-hotkey` 接收按下和松开事件，用 `cpal` 采集系统默认麦克风并统一音频格式。从同一录音流计算短时音量，实时驱动 macOS 和 Windows 上的录音浮层 |
| 语音转文字 | 调用讯飞流式听写，或按插件协议调用自定义 HTTP 服务、本地程序，将结果或错误交回听写流程 |
| 焦点检测与文字写入 | macOS 用 Accessibility API 查询焦点，Windows 优先用 UI Automation 查询焦点。接口不可用时，可通过窗口句柄核对标准 Win32 编辑框。macOS 优先模拟 `⌘V`，必要时通过可写的选区插入文本。Windows 对可精确定位的原生文本框使用系统粘贴消息，其他可确认的编辑控件使用 Unicode 输入。临时使用剪贴板时会检查其是否被用户更新，再决定是否恢复 |

macOS 的目标包含 Intel 和 Apple 芯片，最低系统版本需结合录音等依赖及实机验证确定。macOS 录音需要麦克风授权，跨应用定位和写入需要辅助功能授权。首次按键如出现授权提示，完成授权后松开并重新按住快捷键。Windows 录音受麦克风隐私设置控制，普通权限进程向管理员窗口模拟输入会受系统限制。[Apple 麦克风授权](https://developer.apple.com/documentation/bundleresources/requesting-authorization-for-media-capture-on-macos) · [Apple 辅助功能授权](https://support.apple.com/guide/mac-help/mh43185/mac) · [Windows 输入权限限制](https://learn.microsoft.com/windows/win32/api/winuser/nf-winuser-sendinput)

## 自测

`cargo test --locked` 运行合成音频、讯飞鉴权与 WebSocket 回环、插件、听写流程和 CLI 静默模式测试。默认测试使用模拟音频。验证真实麦克风时，先授权，再运行 `cargo test --locked default_microphone_smoke -- --ignored`，短暂采样仅用于在内存中核验 WAV 格式。

macOS 另提供 AppKit 集成测试，使用私有剪贴板和测试文本控件验证选区替换、并发复制和录音浮层。编译命令见 [native/macos.tests.m](native/macos.tests.m)。完整桌面验收可在目标编辑器中选中一段文字，按住说话并松开，确认音量条没有抢走焦点、结果替换了选区。再试一次，在识别期间切换输入框，检查日志中记录的结果文件。

Windows 的桌面集成测试可在独立测试桌面运行。`cargo test --locked isolated_focus_switch_rejects_old_edit_in_same_window -- --ignored` 验证在同一窗口切换输入框后拒绝向旧目标写入。`cargo test --locked isolated_native_paste_replaces_selection_and_preserves_new_copy -- --ignored` 使用该桌面的剪贴板验证中文选区替换与恢复，请使用空的测试剪贴板。
