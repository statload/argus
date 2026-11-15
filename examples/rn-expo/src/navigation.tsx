// Real React Navigation (container, StackRouter, dispatch events) with the smallest possible
// navigator: it renders the focused screen and nothing else. No native-stack on purpose — the
// example then needs no react-native-screens / safe-area-context native code, and Argus sees the
// same container contract (`__unsafe_action__`, `onStateChange`) as with any navigator.
import React from 'react';
import {
  StackRouter,
  createNavigationContainerRef,
  createNavigatorFactory,
  useNavigationBuilder,
  type ParamListBase,
  type StackNavigationState,
} from '@react-navigation/native';
import { createNavigationTracker } from '@getargus/react-native';

export type RootParams = { Home: undefined; Detail: { id: string }; FullStack: undefined; Offer: undefined };

export const navigationRef = createNavigationContainerRef<RootParams>();

/** Route names only (params stay off): navigation events, app start and screen vitals. */
export const navigationTracker = createNavigationTracker(navigationRef);

function PlainStack(props: { initialRouteName?: string; children: React.ReactNode }) {
  const { state, descriptors, NavigationContent } = useNavigationBuilder(StackRouter, props);
  const focused = (state as StackNavigationState<ParamListBase>).routes[state.index];
  return <NavigationContent>{focused ? descriptors[focused.key]?.render() : null}</NavigationContent>;
}

export const Stack = createNavigatorFactory(PlainStack)();
