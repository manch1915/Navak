// Only the data used by the network log crosses the native port.
const mediaTypes = new Set([
  "*/*", "application/*", "audio/*", "image/*", "text/*", "video/*",
  "application/json", "application/ld+json", "application/javascript", "application/pdf",
  "application/octet-stream", "application/wasm", "application/xml",
  "application/x-www-form-urlencoded", "multipart/form-data",
  "text/css", "text/csv", "text/event-stream", "text/html", "text/javascript", "text/plain", "text/xml",
  "image/avif", "image/gif", "image/jpeg", "image/png", "image/svg+xml", "image/webp",
  "audio/mpeg", "audio/ogg", "video/mp4", "video/webm", "font/woff", "font/woff2",
]);
const resourceTypes = new Set([
  "Document", "Stylesheet", "Image", "Media", "Font", "Script", "TextTrack", "XHR",
  "Fetch", "Prefetch", "EventSource", "WebSocket", "Manifest", "SignedExchange", "Ping",
  "CSPViolationReport", "Preflight", "Other",
]);
const httpMethods = new Set(["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT", "TRACE"]);
const hiddenHeaders = new Map([
  ["authorization", "Authorization"], ["proxy-authorization", "Proxy-Authorization"],
  ["cookie", "Cookie"], ["set-cookie", "Set-Cookie"], ["x-api-key", "X-Api-Key"],
  ["x-auth-token", "X-Auth-Token"], ["x-csrf-token", "X-Csrf-Token"],
]);

function mediaType(value) {
  if (typeof value !== "string" || value.length > 1024) return "";
  const essence = value.split(";", 1)[0].trim().toLowerCase();
  return mediaTypes.has(essence) ? essence : "";
}

function displayUrl(value) {
  if (typeof value !== "string" || value.length > 16384) return "";
  let url;
  try { url = new URL(value); } catch { return ""; }
  if (url.protocol !== "https:" && url.protocol !== "http:") return "";
  const address = url.origin + url.pathname;
  return address.length <= 2048 ? address : "";
}

function headers(raw) {
  const result = {};
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return result;
  for (const key of Object.keys(raw)) {
    const lower = key.toLowerCase();
    if (hiddenHeaders.has(lower)) {
      result[hiddenHeaders.get(lower)] = "‹hidden›";
      continue;
    }
    const value = raw[key];
    if (typeof value !== "string" || value.length > 1024) continue;
    switch (lower) {
      case "content-type": {
        const type = mediaType(value);
        if (type) result["Content-Type"] = type;
        break;
      }
      case "accept": {
        const accepted = [...new Set(value.split(",").map(mediaType).filter(Boolean))];
        if (accepted.length) result.Accept = accepted.join(", ");
        break;
      }
      case "content-length":
        if (/^[0-9]{1,16}$/.test(value)) result["Content-Length"] = value;
        break;
      case "content-encoding":
        if (["br", "gzip", "zstd", "deflate", "identity"].includes(value)) result["Content-Encoding"] = value;
        break;
    }
  }
  return result;
}

export function networkLogEvent(method, params) {
  const requestId = params?.requestId;
  if (typeof requestId !== "string" || !/^[a-zA-Z0-9._:-]{1,128}$/.test(requestId)) return null;
  switch (method) {
    case "Network.requestWillBeSent": {
      const request = params.request;
      if (!request || typeof request !== "object") return null;
      return {
        requestId,
        type: resourceTypes.has(params.type) ? params.type : "Other",
        // Keep the redirect marker for the receiving log, without the previous response.
        ...(params.redirectResponse == null ? {} : { redirectResponse: {} }),
        request: {
          method: httpMethods.has(request.method) ? request.method : "OTHER",
          url: displayUrl(request.url),
          headers: headers(request.headers),
        },
      };
    }
    case "Network.responseReceived": {
      const response = params.response;
      if (!response || typeof response !== "object") return null;
      const status = response.status;
      return {
        requestId,
        response: {
          url: displayUrl(response.url),
          mimeType: mediaType(response.mimeType),
          ...(Number.isInteger(status) && status >= 0 && status <= 599 ? {status} : {}),
          headers: headers(response.headers),
        },
      };
    }
    case "Network.loadingFailed": {
      const knownFormat = typeof params.errorText === "string" && /^net::ERR_[A-Z0-9_]{1,64}$/.test(params.errorText);
      return { requestId, errorText: knownFormat ? params.errorText : "failed" };
    }
    case "Network.loadingFinished":
      return { requestId };
    default:
      return null;
  }
}
