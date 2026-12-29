import React, { useEffect, useState } from 'react';
import { OrderActions, getOrder, type Order } from '../index';

export const OrderDetailPage: React.FC<{ orderId: string }> = ({ orderId }) => {
  const [order, setOrder] = useState<Order | null>(null);

  useEffect(() => {
    void getOrder(orderId).then(setOrder);
  }, [orderId]);

  return (
    <section>
      <h1>Order {order?.id ?? orderId}</h1>
      <OrderActions orderId={orderId} onUpdated={setOrder} />
    </section>
  );
};
