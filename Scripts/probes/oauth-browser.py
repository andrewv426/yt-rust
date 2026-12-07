"""Guest-only OAuth provider for the system-browser handoff test."""

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlencode, urlsplit


class Authorization(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass  # The request URL contains OAuth state.

    def do_GET(self):
        url = urlsplit(self.path)
        if url.path != "/authorize":
            self.send_error(404)
            return
        params = parse_qs(url.query)
        callback = urlsplit(params.get("redirect_uri", [""])[0])
        if not (params.get("client_id") == ["tart-browser-test"]
                and params.get("code_challenge_method") == ["S256"]
                and params.get("code_challenge") and params.get("state")
                and callback.scheme == "http" and callback.hostname == "127.0.0.1"
                and callback.port and not callback.query
                and "Mozilla/" in self.headers.get("User-Agent", "")):
            self.send_error(400, "Unexpected authorization request")
            return
        query = urlencode({"error": "access_denied", "state": params["state"][0]})
        self.send_response(302)
        self.send_header("Location", callback._replace(query=query).geturl())
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        print("Guest browser requested authorization with PKCE and received a denial redirect.", flush=True)


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), Authorization) as server:
        base = f"http://127.0.0.1:{server.server_port}"
        client = {"installed": {"client_id": "tart-browser-test",
                                "auth_uri": base + "/authorize", "token_uri": base + "/token"}}
        temporary = Path("browser-client.tmp")
        temporary.write_text(json.dumps(client))
        temporary.rename("browser-client.json")
        server.serve_forever()
