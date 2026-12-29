// Deliberate dynamic URL trap: static analyzers should report this endpoint as unresolved.
function getApiBase(): string {
  return process.env.API_BASE_URL ?? '/api/v1';
}

export async function callOrderAction(action: string, body?: unknown): Promise<Response> {
  const endpoint = `${getApiBase()}/orders/${action}`;
  return fetch(endpoint, {
    method: body ? 'POST' : 'GET',
    headers: { 'content-type': 'application/json' },
    body: body ? JSON.stringify(body) : undefined,
  });
}
