// Runs at CloudFront for every request, before anything reaches the app.
// A "*" in the list opens the site to everyone. Operator pages stay closed.
var allowed = "ALLOWED";

function handler(event) {
  var request = event.request;
  // Stripe signs its own requests, and the app checks each signature.
  if (request.uri === "/v1/stripe/webhooks" && request.method === "POST") return request;
  var operator = request.uri === "/metrics" || request.uri.indexOf("/health/") === 0;
  var admitted = allowed.indexOf("*") !== -1 || allowed.indexOf(event.viewer.ip) !== -1;
  if (operator || !admitted) {
    return { statusCode: 403, statusDescription: "Forbidden", headers: { "cache-control": { value: "no-store" } } };
  }
  return request;
}
