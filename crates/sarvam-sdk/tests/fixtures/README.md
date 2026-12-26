# SSE fixtures: SYNTHETIC

Every `.sse` file here was **written by hand** from the documented Sarvam
streaming format (https://docs.sarvam.ai/api/token-factory/chat-completions.md,
"Streaming" section) and the OpenAI-compatible tool-call delta format. None of
them were recorded from the live API.

The streamed tool-call delta shape (`delta.tool_calls[{index, id, type,
function{name, arguments}}]`, with `arguments` split across chunks) is **not
documented** by Sarvam for streaming; it is assumed to follow OpenAI. Replace
these files with recorded streams (`curl -N ... > name.sse`) once an API key is
available, and keep the tests passing.

Each file starts with an SSE comment line (`: SYNTHETIC ...`), which parsers
ignore.
