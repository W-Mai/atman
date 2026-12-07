# Media generation

The agent can make images, speech and video with three tools: `image.generate`, `audio.generate` and `video.generate`. Each tool exists only when its section is present in `config.toml` and its connection resolves. They need network approval, like `web.fetch`, and every call goes through the normal approval prompt, which shows the model, the size or length, the host the request goes to, how much of the limit this Flow has used (`used/limit`) and the start of the prompt. A prompt that is cut after 160 characters ends in `…` and gives its full length. Characters that reorder text, such as right-to-left overrides, are removed from that line.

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
size = "1024x1024"               # default; the tool accepts WxH or auto
# response_format = "b64_json"   # only when the service needs the field
max_images_per_call = 4          # at most 10
max_images_per_session = 20
max_image_bytes = 20971520       # at most 20 MiB
timeout_secs = 120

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

Images work with the OpenAI-compatible mode. Speech needs `api = "minimax"`, because MiniMax speech is not OpenAI-shaped: the request goes to `{base_url}/t2a_v2` with `voice_setting` and `audio_setting`, the audio comes back as a hex string inside a JSON answer, and a refusal can arrive with HTTP 200 and a non-zero `base_resp.status_code`. The tool treats such an answer as an error and gives the characters back. MiniMax speech takes at most 10,000 characters per request, and the formats mp3, wav and flac. It needs a voice id: set `voice` in the section, or let the caller give one in each call. Saving the section without `voice` is allowed, because the voice can come with the call. A call that has neither is refused before anything is sent, and its characters are given back.

The limits `max_chars_per_call` and `max_chars_per_session` count each character of the text once, the same for every language. MiniMax documents that it counts a Chinese character as 2 characters when it bills (its guide for long text says so), so for Chinese text the number MiniMax charges can be up to twice the number Atman counts. Set the limits with that in mind. The 10,000-character limit of one MiniMax request is checked against the text as Atman counts it.

```toml
[media.image]
base_url = "https://api.minimaxi.com/v1"
api_key_env = "MINIMAX_API_KEY"
model = "MiniMax-H3-Image"
response_format = "b64_json"     # the picture comes in the answer; `url` mode needs a download host the image section does not offer
size = "1024x1024"               # MiniMax wants an area of at least 655,360 pixels, so do not go smaller

[media.audio]
api = "minimax"
base_url = "https://api.minimaxi.com/v1"
api_key_env = "MINIMAX_API_KEY"
model = "speech-2.8-hd"
voice = "male-qn-qingse"         # a MiniMax voice id
format = "mp3"
```

A MiniMax key works only on the host of the account it was made for. A key from the China platform works on `api.minimaxi.com` and not on `api.minimax.io`, and the other way round. A wrong host answers 401 (`invalid api key`).

When one request of a batch fails, MiniMax still answers 200 and puts an `error` in that item of `data`. The tool then fails with the service's own message.

## Secure connections

HTTPS calls trust the certificate roots that ship with the program and also the roots of the computer (the system store). If `SSL_CERT_FILE` or `SSL_CERT_DIR` is set, the system store is not read at all: the roots come from those variables, and only the roots that ship with the program stay. So a PEM file named there must contain the company CA itself, and a global `SSL_CERT_FILE` left by another tool (conda, nix, some CI images) can hide a company CA that the system store has. Unset the variable to use the system store again. This matters on a company network whose gateway re-signs HTTPS traffic with a company CA: that CA is in the system store, so media calls (and the other direct HTTPS calls of the host, such as model providers and notification delivery) connect. The same rule means a CA that someone installed in the system store is trusted too, as it is by a browser on that computer. Media calls still do not follow redirects, and plain `http` is still accepted only for this computer.

## Limits

Each limit is per Flow: the counters live in `usage.json` beside the files, in the Flow's own `media` folder, so they survive a restart. A call that would pass a limit is refused before anything is sent, with the numbers and the config key to raise. A call gives its amount back only when the service clearly did not accept the work: the connection, name lookup or TLS handshake failed before anything was sent, or the service answered with an HTTP error status (4xx or 5xx). A MiniMax speech answer with a non-zero `base_resp.status_code` is a refusal too, even with HTTP 200. Once the request was sent and the service answered 2xx, even with data that cannot be used, the amount stays counted. So does a request that timed out or was cancelled after it was sent, because the service may still charge for it. A video job that the service accepted keeps its seconds counted too.

An image answer is read up to 64 MiB. When `n` images of the configured maximum size would not fit, the tool sends one request per image, and a failure after the first request keeps the whole amount counted.

The counters are advisory against anyone who can write the `media` folder. An unreadable `usage.json` refuses the call, but a deleted file or `{}` starts the count again at zero, so the limits bound what the agent spends through the tools, not what a person or program with write access to the folder does. The file is flushed to disk on every change, and a failed write refuses the call.

Responses are size limited. A reply larger than the limit is an error, never a cut file. Redirects are not followed. The key is sent only to the configured host. A download URL on another host is refused unless the host is in `download_hosts`, and the key is never sent to such a host.

## Files

Files are saved in `<Flow storage directory>/media/`, named by content (`<32 hex digits>.<extension>`). The same bytes are stored once.

The terminal shows a card with the type, the file name and the size. Expanding it shows the full path. The web workbench shows the same card. A small PNG, JPEG, GIF or WebP (at most 4 MiB, the limit of images in the conversation) is also drawn as a tile that opens full size. Audio, video and larger images offer a Download button. The browser reads the file through `flow.media`, which returns at most 1 MiB per request and is available to operator tokens only.

## Video

`video.generate` returns at once with a task handle. The job appears in `task.list` as kind `media` and `task.kill` cancels it. When the file is saved or the job fails, the agent receives a notice in the same inbox as watcher notifications, and a watcher entry stands for the running job in `watcher.list`. Closing the Flow or shutting the host down cancels a running job at once and sends no notice. A job does not survive a restart of the host: the service may still finish it, but nothing downloads the result.
