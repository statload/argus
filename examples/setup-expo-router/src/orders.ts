// Fails on purpose: the error a device run would resolve to this line.
export function placeOrder(orderId: string): never {
  throw new Error(`order service rejected ${orderId}`);
}
