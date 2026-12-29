package com.commerce.order

data class OrderResponse(
    val id: String,
    val status: String,
    val totalAmount: Long,
    val currency: String,
) {
    companion object {
        fun fromEntity(entity: OrderEntity): OrderResponse = OrderResponse(
            id = entity.id,
            status = entity.status,
            totalAmount = entity.totalAmount,
            currency = entity.currency,
        )
    }
}
