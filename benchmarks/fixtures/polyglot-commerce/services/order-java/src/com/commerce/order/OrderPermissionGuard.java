package com.commerce.order;

import org.springframework.stereotype.Service;

@Service
public class OrderPermissionGuard {
    public void checkCreateOrder(String actorRole) {
        if (!"USER".equals(actorRole) && !"ADMIN".equals(actorRole)) {
            throw new SecurityException("Forbidden: createOrder requires USER or ADMIN");
        }
    }

    public void checkCancelOrder(String actorRole) {
        if (!"USER".equals(actorRole) && !"ADMIN".equals(actorRole)) {
            throw new SecurityException("Forbidden: cancelOrder requires USER or ADMIN");
        }
    }

    public void checkRefundOrder(String actorRole) {
        if (!"SUPPORT".equals(actorRole) && !"ADMIN".equals(actorRole)) {
            throw new SecurityException("Forbidden: refundOrder requires SUPPORT or ADMIN");
        }
    }

    // Intentionally missing checkReturnOrder guard for parity benchmark.
}
