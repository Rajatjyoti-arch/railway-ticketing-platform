// Runs at CloudFront for every request, before anything reaches the app.
var allowed = "ALLOWED";

function handler(event) {
  var request = event.request;
  // Stripe signs its own requests, and the app checks each signature.
  if (request.uri === "/v1/stripe/webhooks" && request.method === "POST") return request;
  var operator = request.uri === "/metrics" || request.uri.indexOf("/health/") === 0;
  if (operator || allowed.indexOf(event.viewer.ip) === -1) {
    return { statusCode: 403, statusDescription: "Forbidden", headers: { "cache-control": { value: "no-store" } } };
  }
  return request;
}
