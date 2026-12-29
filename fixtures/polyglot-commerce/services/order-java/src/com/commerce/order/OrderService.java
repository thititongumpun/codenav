package com.commerce.order;

import org.springframework.stereotype.Service;

@Service
public class OrderService {
    private final PaymentProcessor paymentProcessor;
    private final OrderKafkaProducer kafkaProducer;
    private final OrderPermissionGuard permissionGuard;
    private final OrderNotifier notifier;

    public OrderService(
            PaymentProcessor paymentProcessor,
            OrderKafkaProducer kafkaProducer,
            OrderPermissionGuard permissionGuard,
            OrderNotifier notifier) {
        this.paymentProcessor = paymentProcessor;
        this.kafkaProducer = kafkaProducer;
        this.permissionGuard = permissionGuard;
        this.notifier = notifier;
    }

    public OrderEntity createOrder(String orderId, String customerId, long amount, String currency, String actorRole) {
        permissionGuard.checkCreateOrder(actorRole);
        String txRef = paymentProcessor.charge(orderId, amount, currency);
        if ("DECLINED".equals(txRef)) {
            throw new IllegalStateException("Payment declined for order " + orderId);
        }
        OrderEntity entity = new OrderEntity(orderId, customerId, amount, currency, "CREATED");
        kafkaProducer.publishOrderCreated(entity);
        notifier.charge(TopicNames.ORDER_CREATED);
        notifier.notifyOrderEvent(TopicNames.ORDER_CREATED, orderId);
        return entity;
    }

    public String cancelOrder(String orderId, String reason, String actorRole) {
        permissionGuard.checkCancelOrder(actorRole);
        kafkaProducer.publishOrderCancelled(orderId, reason);
        notifier.notifyOrderEvent(TopicNames.ORDER_CANCELLED, orderId);
        return "CANCELLED";
    }

    public boolean refundOrder(String orderId, long amount, String actorRole) {
        permissionGuard.checkRefundOrder(actorRole);
        boolean ok = paymentProcessor.refund(orderId, amount);
        if (ok) {
            kafkaProducer.publishOrderRefunded(orderId, amount);
            notifier.notifyOrderEvent(TopicNames.ORDER_REFUNDED, orderId);
        }
        return ok;
    }

    public String returnOrder(String orderId, String reason, String actorRole) {
        // Bug: missing permissionGuard.checkReturnOrder(actorRole)
        kafkaProducer.publishOrderReturned(orderId, reason);
        notifier.notifyOrderEvent(TopicNames.ORDER_RETURNED, orderId);
        return "RETURNED";
    }
}
