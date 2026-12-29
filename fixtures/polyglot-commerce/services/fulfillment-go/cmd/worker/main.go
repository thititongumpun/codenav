package main

import (
	"fmt"
	"os"

	"github.com/commerce/fulfillment-go/internal/consumer"
)

func main() {
	brokers := os.Getenv("KAFKA_BROKERS")
	if brokers == "" {
		brokers = "localhost:9092"
	}
	fmt.Printf("starting fulfillment worker brokers=%s topics=%v\n", brokers, consumer.SubscribedTopics)
}
