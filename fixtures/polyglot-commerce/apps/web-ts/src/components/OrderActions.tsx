import React from 'react';
import { cancelOrder, createOrder, getOrder, refundOrder, returnOrder } from '../api/orders';
import type { Order } from '../types/order';

export interface OrderActionsProps {
  orderId: string;
  onUpdated: (order: Order) => void;
}

export const OrderActions: React.FC<OrderActionsProps> = ({ orderId, onUpdated }) => {
  const handleCreate = async () => {
    const order = await createOrder({ customerId: 'cust-1', amount: 1500, currency: 'THB' });
    onUpdated(order);
  };

  const handleCancel = async () => {
    await cancelOrder(orderId, { reason: 'customer_request' });
    onUpdated(await getOrder(orderId));
  };

  const handleRefund = async () => {
    await refundOrder(orderId, { amount: 1500 });
    onUpdated(await getOrder(orderId));
  };

  const handleReturn = async () => {
    await returnOrder(orderId, { reason: 'damaged_item' });
    onUpdated(await getOrder(orderId));
  };

  return (
    <div>
      <button onClick={handleCreate}>Create Order</button>
      <button onClick={handleCancel}>Cancel Order</button>
      <button onClick={handleRefund}>Refund Order</button>
      <button onClick={handleReturn}>Return Order</button>
    </div>
  );
};
