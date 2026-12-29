import type {
  CancelOrderRequest,
  CreateOrderRequest,
  Order,
  RefundOrderRequest,
  ReturnOrderRequest,
} from '../types/order';

export async function createOrder(payload: CreateOrderRequest): Promise<Order> {
  const res = await fetch('/api/v1/orders/create', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(payload),
  });
  return res.json();
}

export async function cancelOrder(id: string, payload: CancelOrderRequest): Promise<{ status: string }> {
  const res = await fetch(`/api/v1/orders/${id}/cancel`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(payload),
  });
  return res.json();
}

export async function refundOrder(id: string, payload: RefundOrderRequest): Promise<{ refunded: boolean }> {
  const res = await fetch(`/api/v1/orders/${id}/refund`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(payload),
  });
  return res.json();
}

export async function returnOrder(id: string, payload: ReturnOrderRequest): Promise<{ status: string }> {
  const res = await fetch(`/api/v1/orders/${id}/return`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(payload),
  });
  return res.json();
}

export async function getOrder(id: string): Promise<Order> {
  const res = await fetch(`/api/v1/orders/${id}`);
  return res.json();
}
