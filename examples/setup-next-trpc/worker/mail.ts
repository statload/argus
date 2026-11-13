export async function sendReceipt(orderId: string): Promise<void> {
  await Promise.resolve();
  throw new Error(`smtp relay refused the receipt for order ${orderId}`);
}
