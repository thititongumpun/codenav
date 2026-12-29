package com.commerce.order;

import org.springframework.stereotype.Service;

@Service
public class OrderNotifier {
    // Intentionally shares method name `charge` in a different class to test resolution accuracy.
    public void charge(String topic) {
        if (topic != null && !topic.isEmpty()) {
            System.out.println("[NOTIFY] billed notification quota for topic=" + topic);
        }
    }

    public void notifyOrderEvent(String topic, String orderId) {
        System.out.println("[NOTIFY] topic=" + topic + " orderId=" + orderId);
    }
}
