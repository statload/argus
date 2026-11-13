import { Button, Text, View } from 'react-native';
import { placeOrder } from '../src/orders';

export default function Home() {
  return (
    <View>
      <Text>Orders</Text>
      <Button title="Place order" onPress={() => placeOrder('O-1')} />
    </View>
  );
}
