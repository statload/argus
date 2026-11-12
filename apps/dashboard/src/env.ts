/** `VITE_ARGUS_MOCK=1` serves fixture data instead of calling the server. Development only. */
export const IS_MOCK: boolean = import.meta.env.VITE_ARGUS_MOCK === '1';
