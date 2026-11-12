// Argus first: the global error handler and the rejection tracker must be in place before the
// app's own modules are evaluated.
import './src/argus';

import { registerRootComponent } from 'expo';
import App from './App';

registerRootComponent(App);
