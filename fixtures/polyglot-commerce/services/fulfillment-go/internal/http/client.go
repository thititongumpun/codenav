package httpclient

import (
	"fmt"
	"net/http"
	"os"
)

type OrderClient struct {
	BaseURL string
	Brokers string
}

func NewOrderClient(baseURL string) *OrderClient {
	return &OrderClient{
		BaseURL: baseURL,
		Brokers: os.Getenv("KAFKA_BROKERS"),
	}
}

func (c *OrderClient) FetchOrder(id string) (*http.Response, error) {
	url := fmt.Sprintf("%s/api/v1/orders/%s", c.BaseURL, id)
	return http.Get(url)
}
