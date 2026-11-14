// Test hook first: the full-stack matrix's "error before init" scenario throws here (src/early.ts).
import './src/early';
// Argus first: the global error handler and the rejection tracker must be in place before the
// app's own modules are evaluated.
import './src/argus';

import { registerRootComponent } from 'expo';
import App from './App';

registerRootComponent(App);
