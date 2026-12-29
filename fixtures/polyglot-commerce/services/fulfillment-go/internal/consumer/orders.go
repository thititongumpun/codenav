package consumer

import "fmt"

// SubscribedTopics intentionally omits "orders.returned.v1" for feature parity benchmark.
var SubscribedTopics = []string{
	"orders.created.v1",
	"orders.cancelled.v1",
	"orders.refunded.v1",
}

func HandleOrderEvent(topic string, orderID string) error {
	switch topic {
	case "orders.created.v1":
		fmt.Printf("reserve inventory for order=%s\n", orderID)
		return nil
	case "orders.cancelled.v1":
		fmt.Printf("release inventory for order=%s\n", orderID)
		return nil
	case "orders.refunded.v1":
		fmt.Printf("stop shipment for refunded order=%s\n", orderID)
		return nil
	default:
		return fmt.Errorf("unhandled topic: %s", topic)
	}
}
