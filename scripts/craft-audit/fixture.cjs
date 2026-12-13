const { createServer } = require("node:http");
const { setTimeout: delay } = require("node:timers/promises");

const models = ["lantern:8b", "lantern-thinking-vision:8b", "lantern-long-context-instruct-preview:32b"];
const answer = ["The sample ", "contains two ", "colors."];

async function respond(req, res) {
  req.resume();
  if (req.method === "GET" && req.url === "/api/tags") {
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ models: models.map(name => ({ name })) }));
    return;
  }
  if (req.method !== "POST" || req.url !== "/v1/chat/completions") {
    res.writeHead(404).end();
    return;
  }
  res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-cache" });
  for (const part of [...answer, null]) {
    await delay(180);
    if (res.destroyed) return;
    const delta = part ? { content: part } : {};
    const choice = { index: 0, delta, finish_reason: part ? null : "stop" };
    res.write(`data: ${JSON.stringify({ choices: [choice] })}\n\n`);
  }
  res.end("data: [DONE]\n\n");
}

module.exports = { models, answer: answer.join(""), fixture: () => createServer(respond) };
