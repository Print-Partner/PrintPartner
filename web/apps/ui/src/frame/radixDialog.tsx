import {
  Content as RadixContent,
  Root as RadixRoot,
  type DialogContentProps,
  type DialogProps,
} from "@radix-ui/react-dialog";
import { useDialogPress } from "./press";
import { SignedOutBanner } from "./SignedOutBanner";

/**
 * Radix Dialog for every modal in the app, with `Root` keeping presses on their own side. ESLint
 * refuses a direct import of the package, so no dialog can be made without that.
 */
export { Close, Overlay, Portal, Title } from "@radix-ui/react-dialog";

/** Mount it only while the dialog is open. */
export function Root(props: DialogProps) {
  useDialogPress();
  return <RadixRoot {...props} />;
}

export function Content({ children, ...props }: DialogContentProps) {
  return (
    <RadixContent {...props}>
      <SignedOutBanner />
      {children}
    </RadixContent>
  );
}
