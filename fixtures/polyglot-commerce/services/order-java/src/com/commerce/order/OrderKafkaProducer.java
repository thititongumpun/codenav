package com.commerce.order;

import org.springframework.stereotype.Service;

@Service
public class OrderKafkaProducer {
    public void publish(String topic, String key, String payload) {
        System.out.println("[KAFKA] topic=" + topic + " key=" + key + " payload=" + payload);
    }

    public void publishOrderCreated(OrderEntity order) {
        publish(TopicNames.ORDER_CREATED, order.getId(), "CREATED:" + order.getTotalAmount());
    }

    public void publishOrderCancelled(String orderId, String reason) {
        publish(TopicNames.ORDER_CANCELLED, orderId, "CANCELLED:" + reason);
    }

    public void publishOrderRefunded(String orderId, long amount) {
        publish(TopicNames.ORDER_REFUNDED, orderId, "REFUNDED:" + amount);
    }

    public void publishOrderReturned(String orderId, String reason) {
        publish(TopicNames.ORDER_RETURNED, orderId, "RETURNED:" + reason);
    }
}
