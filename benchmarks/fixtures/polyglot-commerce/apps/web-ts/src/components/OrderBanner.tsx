import React from 'react';

// Distractor UI component mentioning /api/v1/orders only in help copy.
export const OrderBanner: React.FC = () => (
  <aside>
    Orders API documentation lives at /api/v1/orders (status updates may take up to 30 seconds).
  </aside>
);
