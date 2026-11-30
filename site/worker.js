export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (
      url.hostname === "www.getnacho.app" ||
      url.hostname === "www.nachobot.dev" ||
      url.hostname === "www.nachoapp.dev"
    ) {
      url.hostname = url.hostname.slice(4);
      return Response.redirect(url.toString(), 301);
    }
    if (url.hostname === "nachoapp.dev" && url.pathname === "/") {
      return Response.redirect("https://getnacho.app/download/", 302);
    }
    if (url.hostname === "nachobot.dev" && url.pathname === "/") {
      return Response.redirect("https://getnacho.app/", 302);
    }

    const response = await env.ASSETS.fetch(request);
    const headers = new Headers(response.headers);
    headers.set("X-Content-Type-Options", "nosniff");
    headers.set("Referrer-Policy", "strict-origin-when-cross-origin");
    headers.set("X-Frame-Options", "DENY");
    if (url.pathname.endsWith(".md") || url.pathname === "/llms.txt") {
      headers.set("Content-Type", "text/plain; charset=utf-8");
      headers.set("Access-Control-Allow-Origin", "*");
    }
    return new Response(response.body, {
      status: response.status,
      statusText: response.statusText,
      headers,
    });
  },
};
