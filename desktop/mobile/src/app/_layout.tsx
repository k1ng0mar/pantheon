import '../connect/polyfill.ts';
import { DarkTheme, DefaultTheme, Stack, ThemeProvider } from 'expo-router';
import { useFonts } from 'expo-font';
import { useEffect } from 'react';
import { ActivityIndicator, StyleSheet, Text, useColorScheme, View } from 'react-native';
import cascadiaCode from '../../assets/fonts/cascadia-code.woff2';
import { connect } from '../connect/client.ts';
import { useStatus } from '../store/index.ts';

export default function RootLayout() {
  const colorScheme = useColorScheme();
  const { ready, signedIn } = useStatus();
  // Bundled Cascadia Code. If it ever fails to load the app still runs on the
  // platform monospace instead of sitting on a blank screen.
  const [fontReady, fontError] = useFonts({ 'Cascadia Code': cascadiaCode });
  useEffect(() => { void connect.init(); }, []);
  // Never a blank screen while secrets/font load: say what is happening.
  if (!ready || (!fontReady && !fontError)) {
    const dark = colorScheme === 'dark';
    return (
      <View style={[styles.loading, { backgroundColor: dark ? '#141218' : '#fdf8fd' }]} accessibilityRole="progressbar" accessibilityLabel="Loading Pantheon">
        <ActivityIndicator color="#7223FF" />
        <Text style={{ color: dark ? '#e6e0e9' : '#1d1b20', fontSize: 16 }}>Loading Pantheon…</Text>
      </View>
    );
  }
  return (
    <ThemeProvider value={colorScheme === 'dark' ? DarkTheme : DefaultTheme}>
      <Stack screenOptions={{ headerShown: false }}>
        <Stack.Screen name="index" />
        <Stack.Protected guard={signedIn}>
          <Stack.Screen name="(tabs)" />
          <Stack.Screen name="new-task" options={{ presentation: 'formSheet', sheetAllowedDetents: [0.75, 1], sheetGrabberVisible: true, headerShown: true, title: 'New task' }} />
        </Stack.Protected>
        <Stack.Protected guard={!signedIn}>
          <Stack.Screen name="sign-in" />
        </Stack.Protected>
      </Stack>
    </ThemeProvider>
  );
}

const styles = StyleSheet.create({ loading: { flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 } });
