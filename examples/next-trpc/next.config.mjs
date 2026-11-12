import { withArgus } from '@getargus/build-tools/next';

// No NEXT_PUBLIC_ARGUS_DSN: the same build runs against any Argus (see app/layout.tsx).
export default withArgus({}, { serverSourceMaps: true });
