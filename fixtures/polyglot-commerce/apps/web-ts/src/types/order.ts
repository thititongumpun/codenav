export type OrderStatus = 'CREATED' | 'CANCELLED' | 'REFUNDED' | 'RETURNED';

export interface Order {
  id: string;
  status: OrderStatus;
  totalAmount: number;
  currency: string;
}

export interface CreateOrderRequest {
  customerId: string;
  amount: number;
  currency: string;
}

export interface CancelOrderRequest {
  reason: string;
}

export interface RefundOrderRequest {
  amount: number;
}

export interface ReturnOrderRequest {
  reason: string;
}
