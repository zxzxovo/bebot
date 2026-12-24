import { forwardRef } from 'react'
import {
  ArrowRight as KubaiArrowRight,
  ArrowUp as KubaiArrowUp,
  AtSign as KubaiAtSign,
  BookOpen as KubaiBookOpen,
  Brain as KubaiBrain,
  Check as KubaiCheck,
  ChevronDown as KubaiChevronDown,
  ChevronRight as KubaiChevronRight,
  ChevronUp as KubaiChevronUp,
  Circle as KubaiCircle,
  CircleCheck as KubaiCircleCheck,
  CircleHelp as KubaiCircleHelp,
  Clock as KubaiClock,
  Copy as KubaiCopy,
  Download as KubaiDownload,
  Eye as KubaiEye,
  EyeOff as KubaiEyeOff,
  Globe as KubaiGlobe,
  ImagePlus as KubaiImagePlus,
  Info as KubaiInfo,
  KeyRound as KubaiKeyRound,
  Link2 as KubaiLink2,
  ListChecks as KubaiListChecks,
  LoaderCircle as KubaiLoaderCircle,
  LogOut as KubaiLogOut,
  Menu as KubaiMenu,
  MessageCircle as KubaiMessageCircle,
  MessageSquare as KubaiMessageSquare,
  Moon as KubaiMoon,
  OctagonX as KubaiOctagonX,
  Pencil as KubaiPencil,
  Play as KubaiPlay,
  Plug as KubaiPlug,
  Plus as KubaiPlus,
  Quote as KubaiQuote,
  RotateCw as KubaiRotateCw,
  Search as KubaiSearch,
  Send as KubaiSend,
  Shield as KubaiShield,
  Sliders as KubaiSliders,
  Sparkles as KubaiSparkles,
  SquarePen as KubaiSquarePen,
  Sun as KubaiSun,
  Trash as KubaiTrash,
  TriangleAlert as KubaiTriangleAlert,
  Unlink as KubaiUnlink,
  UserRound as KubaiUserRound,
  Users as KubaiUsers,
  Wrench as KubaiWrench,
  X as KubaiX,
} from 'kubai-icons-react/line'
import type { KubaiIconComponent, KubaiIconProps } from 'kubai-icons-react/line'

/**
 * App icon set — Kubai Icons, line style (24px grid, 2px stroke, currentColor).
 *
 * Icons default to `trigger="auto"`: the hover motion plays from the closest button,
 * link or menu item around the icon, while state glyphs (check, chevrons, loader) stay
 * still. Pass `trigger="hover"` / `"none"` or `strokeWidth` per icon when needed.
 */
function kubaiIcon(Icon: KubaiIconComponent, displayName: string): KubaiIconComponent {
  const Wrapped = forwardRef<SVGSVGElement, KubaiIconProps>((props, ref) => (
    <Icon ref={ref} trigger="auto" {...props} />
  ))
  Wrapped.displayName = displayName
  return Wrapped
}

export const ArrowRight = kubaiIcon(KubaiArrowRight, 'ArrowRight')
export const ArrowUp = kubaiIcon(KubaiArrowUp, 'ArrowUp')
export const AtSign = kubaiIcon(KubaiAtSign, 'AtSign')
export const BookOpen = kubaiIcon(KubaiBookOpen, 'BookOpen')
export const Brain = kubaiIcon(KubaiBrain, 'Brain')
export const Check = kubaiIcon(KubaiCheck, 'Check')
export const ChevronDown = kubaiIcon(KubaiChevronDown, 'ChevronDown')
export const ChevronRight = kubaiIcon(KubaiChevronRight, 'ChevronRight')
export const ChevronUp = kubaiIcon(KubaiChevronUp, 'ChevronUp')
export const Circle = kubaiIcon(KubaiCircle, 'Circle')
export const CircleCheck = kubaiIcon(KubaiCircleCheck, 'CircleCheck')
export const CircleHelp = kubaiIcon(KubaiCircleHelp, 'CircleHelp')
export const Clock = kubaiIcon(KubaiClock, 'Clock')
export const Copy = kubaiIcon(KubaiCopy, 'Copy')
export const Download = kubaiIcon(KubaiDownload, 'Download')
export const Eye = kubaiIcon(KubaiEye, 'Eye')
export const EyeOff = kubaiIcon(KubaiEyeOff, 'EyeOff')
export const Globe = kubaiIcon(KubaiGlobe, 'Globe')
export const ImagePlus = kubaiIcon(KubaiImagePlus, 'ImagePlus')
export const Info = kubaiIcon(KubaiInfo, 'Info')
export const KeyRound = kubaiIcon(KubaiKeyRound, 'KeyRound')
export const Link2 = kubaiIcon(KubaiLink2, 'Link2')
export const ListChecks = kubaiIcon(KubaiListChecks, 'ListChecks')
export const LoaderCircle = kubaiIcon(KubaiLoaderCircle, 'LoaderCircle')
export const LogOut = kubaiIcon(KubaiLogOut, 'LogOut')
export const Menu = kubaiIcon(KubaiMenu, 'Menu')
export const MessageCircle = kubaiIcon(KubaiMessageCircle, 'MessageCircle')
export const MessageSquare = kubaiIcon(KubaiMessageSquare, 'MessageSquare')
export const Moon = kubaiIcon(KubaiMoon, 'Moon')
export const OctagonX = kubaiIcon(KubaiOctagonX, 'OctagonX')
export const Pencil = kubaiIcon(KubaiPencil, 'Pencil')
export const Play = kubaiIcon(KubaiPlay, 'Play')
export const Plug = kubaiIcon(KubaiPlug, 'Plug')
export const Plus = kubaiIcon(KubaiPlus, 'Plus')
export const Quote = kubaiIcon(KubaiQuote, 'Quote')
export const RotateCw = kubaiIcon(KubaiRotateCw, 'RotateCw')
export const Search = kubaiIcon(KubaiSearch, 'Search')
export const Send = kubaiIcon(KubaiSend, 'Send')
export const Shield = kubaiIcon(KubaiShield, 'Shield')
export const Sliders = kubaiIcon(KubaiSliders, 'Sliders')
export const Sparkles = kubaiIcon(KubaiSparkles, 'Sparkles')
export const SquarePen = kubaiIcon(KubaiSquarePen, 'SquarePen')
export const Sun = kubaiIcon(KubaiSun, 'Sun')
export const Trash = kubaiIcon(KubaiTrash, 'Trash')
export const TriangleAlert = kubaiIcon(KubaiTriangleAlert, 'TriangleAlert')
export const Unlink = kubaiIcon(KubaiUnlink, 'Unlink')
export const UserRound = kubaiIcon(KubaiUserRound, 'UserRound')
export const Users = kubaiIcon(KubaiUsers, 'Users')
export const Wrench = kubaiIcon(KubaiWrench, 'Wrench')
export const X = kubaiIcon(KubaiX, 'X')
