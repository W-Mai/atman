# Media generation

The agent can make images, speech and video with three tools: `image.generate`, `audio.generate` and `video.generate`. Each tool exists only when its section is present in `config.toml` and its connection resolves. They need network approval, like `web.fetch`, and every call goes through the normal approval prompt, which shows the model, the size or length, the host the request goes to, how much of the limit this Flow has used (`used/limit`), an `options:` line with every option that is set (see Options) and the start of the prompt. A prompt that is cut after 160 characters ends in `…` and gives its full length. Characters that reorder text, such as right-to-left overrides, are removed from that line.

The model does not see what it makes. The tool result lists each file with its path, MIME type and size. `image.generate` takes `show = true` to attach the images to the next model call, the same way `image.read` does. Only the images of that turn are sent to the model.

## Configuration

Image and speech use the OpenAI-compatible endpoints `POST {base_url}/images/generations` and `POST {base_url}/audio/speech`. Speech also has a MiniMax mode, `api = "minimax"`, which posts to `{base_url}/t2a_v2` (see MiniMax below). Video uses a generic submit, poll and download shape that the configuration describes, so no service is built in.

A section takes its connection from a configured `[providers.*]` entry (`provider = "name"`, an `openai` or `openai-compat` entry) or from its own `base_url` with `api_key_env` or `api_key`. An own `base_url` or key wins over the provider's. The base URL must use `https`. Plain `http` is accepted only for this computer (`localhost`, a `*.localhost` name or a loopback address such as `127.0.0.1`), because the key is sent with every request. A section whose connection does not resolve is left out, and a warning says why. A misspelled key is an error and turns media generation off.

You can also set this up without editing `config.toml`. In the terminal, open the command palette, choose Host Settings (searching for `media` finds it), pick a host, then choose Media generation, and open Image, Audio or Video. In the web client, open the command list of a conversation and choose Media generation. Both pages show the same fields with their help and defaults, and they check a section before anything is written: a bad address, a bad limit or an unknown provider is refused. A key variable that is not set where the check runs, or a provider that has no key, does not stop the save, because the daemon that runs the tool may live elsewhere. The page then warns that the tool will not start until the variable is set. They keep your other settings and comments, and a key you stored with `api_key` stays in the file and is never shown: the page only says that one is set. For the connection, enter the name of the environment variable in `api_key_env`, not the key. The pages accept only a name made of upper case letters, digits and `_`, not starting with a digit, at most 64 characters, because a pasted key is often letters and digits too. Removing a section also deletes a key stored in it. A saved section is read when a Session's tools are built, so it applies to Sessions created after the save. A Session that is already open keeps the tools it started with, and so does a terminal program that is already running: start a new Session, or restart the daemon or the program, to pick the change up. The Video page has an Add from example button that fills every field with the example below. Only an operator can open these pages. A paired device cannot read or change them.

Known limits of the pages: they cannot save while the `[providers]` block of `config.toml` does not parse (fix that first), and they cannot save a `[media]` written as an inline table (`media = { image = { ... } }`); write it as `[media.image]` tables. A `config.toml` that is a symbolic link is replaced by a plain file when a page saves. Several people editing at once is safe but not merged: the second save is refused with "Media settings changed" and the page reads again, keeping what you typed.

```toml
[media.image]
provider = "gateway"             # reuse the key and base URL of [providers.gateway]
model = "image-model"
size = "1024x1024"               # default; the tool accepts WxH or auto (see Options for max_pixels)
# response_format = "b64_json"   # only when the service needs the field
max_images_per_call = 4          # at most 10
max_images_per_session = 20
max_image_bytes = 20971520       # at most 20 MiB
timeout_secs = 120                # 600 is the default for api = "minimax"

[media.audio]
base_url = "https://speech.example/v1"
api_key_env = "SPEECH_API_KEY"
model = "speech-model"
voice = "calm"
format = "mp3"                   # mp3, wav, opus, aac or flac
max_chars_per_call = 4096
max_chars_per_session = 20000
max_audio_bytes = 16777216

[media.video]
base_url = "https://video.example/v1"
api_key_env = "VIDEO_API_KEY"
model = "video-model"
submit_path = "/videos"          # POST {model, prompt, seconds}
status_path = "/videos/{id}"     # GET; {id} is the job id
id_field = "id"                  # dot path in the submit response
status_field = "status"          # dot path in the status response
done_values = ["completed"]
failed_values = ["failed", "error", "cancelled"]
error_field = "error"
url_field = "result.url"         # dot path to the file; or:
# download_path = "/videos/{id}/content"
# download_hosts = ["cdn.example"]   # other hosts a file URL may use
poll_interval_ms = 5000
job_timeout_secs = 900
default_seconds = 5
max_seconds_per_call = 30
max_seconds_per_session = 60
max_concurrent = 2
max_video_bytes = 268435456
```

## MiniMax

Images work with the OpenAI-compatible mode, and `api = "minimax"` adds the MiniMax options (see Options below). Speech needs `api = "minimax"`, because MiniMax speech is not OpenAI-shaped: the request goes to `{base_url}/t2a_v2` with `voice_setting` and `audio_setting`, the audio comes back as a hex string inside a JSON answer, and a refusal can arrive with HTTP 200 and a non-zero `base_resp.status_code`. The tool treats such an answer as an error and gives the characters back. MiniMax speech takes at most 10,000 characters per request, and the formats mp3, wav and flac. It needs a voice id: set `voice` in the section, or let the caller give one in each call. Saving the section without `voice` is allowed, because the voice can come with the call. A call that has neither is refused before anything is sent, and its characters are given back.

The limits `max_chars_per_call` and `max_chars_per_session` count each character of the text once, the same for every language. MiniMax documents that it counts a Chinese character as 2 characters when it bills (its guide for long text says so), so for Chinese text the number MiniMax charges can be up to twice the number Atman counts. Set the limits with that in mind. The 10,000-character limit of one MiniMax request is checked against the text as Atman counts it.

```toml
[media.image]
api = "minimax"
base_url = "https://api.minimaxi.com/v1"
api_key_env = "MINIMAX_API_KEY"
model = "MiniMax-H3-Image"
response_format = "b64_json"     # the picture comes in the answer; `url` mode needs a download host the image section does not offer
resolution = "2K"                # about 2048x2048. 1K is about 1024x1024, which is soft. A 2K image costs about four times a 1K one.
aspect_ratio = "1:1"             # with resolution the size is `auto`, so leave `size` out
output_format = "jpeg"
output_compression = 100         # MiniMax defaults to 95
# timeout_secs = 600             # the default for minimax: it waits that long for a large image

[media.audio]
api = "minimax"
base_url = "https://api.minimaxi.com/v1"
api_key_env = "MINIMAX_API_KEY"
model = "speech-2.8-hd"
voice = "male-qn-qingse"         # a MiniMax voice id
format = "mp3"
```

With `api = "minimax"` the shape of an image is given either as a size such as `2048x2048`, or as `aspect_ratio` and `resolution` with the size `auto`. MiniMax does not take both at once, and Atman does not turn one into the other. A larger resolution gives a sharper picture and costs more. The answer's `revised_prompt` (the prompt MiniMax drew from, when it rewrote yours) is in the tool result as `revised_prompts`.

A MiniMax key works only on the host of the account it was made for. A key from the China platform works on `api.minimaxi.com` and not on `api.minimax.io`, and the other way round. A wrong host answers 401 (`invalid api key`).

When one request of a batch fails, MiniMax still answers 200 and puts an `error` in that item of `data`. The tool then fails with the service's own message.

## Options

Services share a few options, with different names, units and ranges. Atman has one name and one meaning for each, and the section's service type (`api`) maps it to the service's own field.

The rule: **an option is sent only when it is set, and only to a service type that supports it.** An option that is not set is not sent, and the service's default applies. Saving a section that sets an option its service type does not support is refused, and the message names the service types that do support it. A call is refused before anything is sent, and nothing is counted, when it passes an option the type does not support, a value outside its range, or two things the service does not take together. Atman never drops an option silently, never rounds a value, and never turns a size into a ratio or a resolution. It converts only when the conversion is exact: `prompt_rewrite = false` becomes `disable_prompt_enhanced = true`, kbit/s become bit/s, an integer becomes a number in a body. Ranges that depend on the model (for example which ratios a model takes) are not checked here: the service's own message is shown.

### What each service type supports

| Kind | Option | Type | `openai` | `minimax` | The model may pass it |
|---|---|---|---|---|---|
| image | `aspect_ratio` | `X:Y` (1:3 to 3:1) or `auto` | no | `aspect_ratio` | yes |
| image | `resolution` | `1K`, `2K`, `4K` | no | `area` | yes |
| image | `output_format` | `png`, `jpeg`, `webp` | `output_format` | `output_format` | no |
| image | `output_compression` | 0 to 100, for jpeg and webp | `output_compression` | `output_compression` | no |
| image | `prompt_rewrite` | on or off | no | `disable_prompt_enhanced` (the other way round) | no |
| image | `seed` | whole number | no | no | yes, once a type supports it |
| image | `max_pixels` | pixels per image | a limit of Atman, not sent | the same | no |
| speech | `speed` | 0.5 to 2 | `speed` | `voice_setting.speed` | yes |
| speech | `pitch` | whole semitones, -12 to 12 | no | `voice_setting.pitch` | yes |
| speech | `language` | MiniMax's names, or `auto` (not tags like `en-US`) | no | `language_boost` | yes |
| speech | `style` | openai: a line of text. minimax: happy, sad, angry, fearful, disgusted, surprised, calm, fluent, whisper | `instructions` | `voice_setting.emotion` | yes |
| speech | `sample_rate` | 8000, 16000, 22050, 24000, 32000, 44100 Hz | no | `audio_setting.sample_rate` (not set: 32000) | no |
| speech | `bitrate` | 32, 64, 128, 256 kbit/s, format mp3 | no | `audio_setting.bitrate` | no |

No image service type supports `seed` yet. The settings pages do not show it and the model's tool schema does not offer it. The key stays in the config file so that a gateway type added later has a place, and a section that sets it is refused with that message. Alibaba, Google, Azure, ElevenLabs, Stability, Black Forest Labs and Seedream are not service types: one that offers an OpenAI-shaped endpoint works with `api = "openai"`, and `extra` reaches its own fields.

Video has no service type. Its options are placeholders of the body template (below), and the support table is the template: a typed option that is set but has no placeholder in the body is refused at save, and a call that passes one the body has no place for is refused.

An image size and the two other ways to ask for one (`aspect_ratio`, `resolution`) are checked together. With `api = "minimax"`:

- A `size` of `WxH` cannot be combined with `aspect_ratio` or `resolution`. Saving such a section is refused, and so is a call that mixes them.
- A `size` that is not set is `1024x1024`, or `auto` when a ratio or a resolution is set.
- `prompt_rewrite = false` needs a size of `WxH`, or an `aspect_ratio` of the form `X:Y`.

`max_pixels` (default 4,194,304, which is 2048x2048) limits one image. `WxH` counts as its product. For `api = "minimax"`, `auto` counts as 16,777,216 (4096x4096, the area MiniMax uses when none is given), and the resolutions count as 1,048,576, 4,194,304 and 16,777,216. For `api = "openai"`, `auto` counts as 1,572,864 (1536x1024). This is an estimate: OpenAI decides the real size of `auto`, and a gateway or a newer model may pick a larger one, so set an explicit `size` when the limit matters. A section or a call over the limit is refused before anything is sent, so a `4K` image needs `max_pixels = 16777216` in the section. A section written before this limit existed, with a `size` above `max_pixels` such as `4096x4096` or `3840x2160`, stops loading after the upgrade. The notice names `max_pixels`; raise it in that section to load the tool again.

A request to MiniMax can take up to 600 seconds, and MiniMax charges for an image that it finishes after the client gave up. The default `timeout_secs` for `api = "minimax"` images is therefore 600 and for the other types 120. A request that times out may still be charged, and a retry is charged again.

OpenAI has announced that the speech models `tts-1`, `tts-1-hd` and `gpt-4o-mini-tts` end on 2027-01-06. `api = "openai"` for speech stays: other services and local servers use the same shape.

### Per call and per section

The model may pass, in one call, only what changes the content or the shape of one result: `aspect_ratio`, `resolution` and `seed` for images, `speed`, `pitch`, `language`, `style` and `voice` for speech, `aspect_ratio`, `seed`, `negative_prompt` and `seconds` for video. The tool offers each of them only when its service type or body takes it. A value from a call is checked against the section's limits first, and it wins over the section's default. The owner alone sets what changes quality, cost or policy: `output_format`, `output_compression`, `prompt_rewrite`, `max_pixels`, `sample_rate`, `bitrate`, the video `resolution`, `audio` and `watermark`, `headers`, `body` and `extra`.

The approval prompt has one more line, `options: …`, with every option that is set in the order of the tables above, for example `options: ratio 16:9, resolution 2K, jpeg q100, rewrite off, extra 1 key: steps=30`. A text that the model chose (a style or a negative prompt) shows its first 40 characters and its length. The line is bounded like the prompt, and the options of the section are in it too, so the owner sees the whole request.

### The extra table

`extra` carries request fields that have no option of their own, for example MiniMax's `voice_setting.vol`:

```toml
[media.audio.extra]
"voice_setting.vol" = 2
text_normalization_mode = "basic"
```

- It adds to the body of the request. Not to the headers and not to the address.
- A value is text, a number, `true` or `false`, or a list of those. A key may be a path with dots, at most 3 parts of letters, digits, `_` and `-`. At most 32 keys, and a value of at most 256 bytes.
- Only the owner sets it. The model cannot set or see it, and the approval line shows every key and value.
- A key that a typed option sets is refused (`use that option`), and so is a key that Atman writes itself (`size`, `voice`, `audio_setting.format`, …). A key that another service type's option sets is free, which is how a gateway's own field is reached.
- Refused keys: `model`, `prompt`, `input`, `text`, `content`, `n`, `stream`, `response_format`, `voice_setting.voice_id`, `user`, `safety_identifier`, `callback_url`, `webhook_url`, `webhook_secret`, any key that ends in `url` or `uri`, and any key that looks like a credential (`auth`, `authorization`, `bearer`, `credential`, or a part that ends in `key`, `token`, `secret` or `password`). Case, `-` and `_` do not matter, so `callbackUrl`, `image-url`, `x-api-key` and `accessKey` are refused, and so is `Model` for `model`. Ordinary words such as `monkey` and `keyframes` are fine. Two keys where one is inside the other (`a` and `a.b`) are refused together. An address could send data to a host that is not configured, and a key does not belong in the file.
- In the pages it is a list of `key=value` lines: one per line in the web page, separated by `;` in the terminal page, where a `;` inside a value is written `\;` and a `\` before a `;` or at the end of an item is written `\\`. A bare value that is not valid TOML is text (`hd`); text in quotes, numbers, `true`, `false` and `[1, 2]` keep their type.

### Video body and headers

Without `body`, `video.generate` posts `{"model", "prompt", "seconds"}` as before. A `body` is a JSON object with placeholders: `{model}`, `{prompt}`, `{duration}`, `{aspect_ratio}`, `{resolution}`, `{seed}`, `{negative_prompt}`, `{audio}` and `{watermark}`. `{prompt}` and `{duration}` are needed. The tool argument stays `seconds`; `{duration}` is its value. The template is filled as a tree, so a prompt can never break the JSON. A value that is exactly one placeholder takes the type of its option, so `"{duration}"` becomes the number `5` and `"{audio}"` becomes `true`. `{model}`, `{prompt}` and `{duration}` may also sit inside a longer text. An option that is not set takes its field out of the body. `headers` are sent with each request to the service's own paths (submit, status and a file on its own address), besides the key. They are never sent to another host and never hold a key: `Authorization`, cookies and anything that looks like a credential are refused.

```toml
[media.video]
base_url = "https://video.example/v1"
api_key_env = "VIDEO_API_KEY"
model = "video-model"
url_field = "result.url"         # the paths and the answer fields are those of your service, as above
body = '''{"model": "{model}", "content": [{"type": "text", "text": "{prompt}"}], "duration": "{duration}", "resolution": "{resolution}", "ratio": "{aspect_ratio}", "generate_audio": "{audio}"}'''
resolution = "720p"              # the service's own word
aspect_ratio = "16:9"            # the default; a call may pass its own
audio = true

[media.video.headers]
X-Async = "enable"
```

The body above is the shape of services that take a `content` list; one that wants `input` and `parameters` objects is written the same way, with the placeholders in its own places. Image input for video (a first frame or a reference) is not supported yet.

## Secure connections

HTTPS calls trust the certificate roots that ship with the program and also the roots of the computer (the system store). If `SSL_CERT_FILE` or `SSL_CERT_DIR` is set, the system store is not read at all: the roots come from those variables, and only the roots that ship with the program stay. So a PEM file named there must contain the company CA itself, and a global `SSL_CERT_FILE` left by another tool (conda, nix, some CI images) can hide a company CA that the system store has. Unset the variable to use the system store again. This matters on a company network whose gateway re-signs HTTPS traffic with a company CA: that CA is in the system store, so media calls (and the other direct HTTPS calls of the host, such as model providers and notification delivery) connect. The same rule means a CA that someone installed in the system store is trusted too, as it is by a browser on that computer. Media calls still do not follow redirects, and plain `http` is still accepted only for this computer.

## Limits

Each limit is per Flow: the counters live in `usage.json` beside the files, in the Flow's own `media` folder, so they survive a restart. A call that would pass a limit is refused before anything is sent, with the numbers and the config key to raise. A call gives its amount back only when the service clearly did not accept the work: the connection, name lookup or TLS handshake failed before anything was sent, or the service answered with an HTTP error status (4xx or 5xx). A MiniMax speech or image answer with a non-zero `base_resp.status_code` is a refusal too, even with HTTP 200. Once the request was sent and the service answered 2xx, even with data that cannot be used, the amount stays counted. So does a request that timed out or was cancelled after it was sent, because the service may still charge for it. A video job that the service accepted keeps its seconds counted too.

An image answer is read up to 64 MiB. When `n` images of the configured maximum size would not fit, the tool sends one request per image, and a failure after the first request keeps the whole amount counted.

The counters are advisory against anyone who can write the `media` folder. An unreadable `usage.json` refuses the call, but a deleted file or `{}` starts the count again at zero, so the limits bound what the agent spends through the tools, not what a person or program with write access to the folder does. The file is flushed to disk on every change, and a failed write refuses the call.

Responses are size limited. A reply larger than the limit is an error, never a cut file. Redirects are not followed. The key is sent only to the configured host. A download URL on another host is refused unless the host is in `download_hosts`, and the key is never sent to such a host.

## Files

Files are saved in `<Flow storage directory>/media/`, named by content (`<32 hex digits>.<extension>`). The same bytes are stored once.

The terminal shows a card with the type, the file name and the size. Expanding it shows the full path. The web workbench shows the same card. A small PNG, JPEG, GIF or WebP (at most 4 MiB, the limit of images in the conversation) is also drawn as a tile that opens full size. Audio, video and larger images offer a Download button. The browser reads the file through `flow.media`, which returns at most 1 MiB per request and is available to operator tokens only.

## Video

`video.generate` returns at once with a task handle. The job appears in `task.list` as kind `media` and `task.kill` cancels it. When the file is saved or the job fails, the agent receives a notice in the same inbox as watcher notifications, and a watcher entry stands for the running job in `watcher.list`. Closing the Flow or shutting the host down cancels a running job at once and sends no notice. A job does not survive a restart of the host: the service may still finish it, but nothing downloads the result.
