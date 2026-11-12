import { withArgus } from '@argus-sdk/build-tools/next';

export default withArgus(
  { env: { NEXT_PUBLIC_ARGUS_DSN: process.env.ARGUS_DSN } },
  { serverSourceMaps: true },
);
