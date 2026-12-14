// BKPT modification (2026-10-20): load icons from the dedicated bkpt-component directory.
use crate::{ActiveTheme, Sizable, Size};
use gpui::{
    prelude::FluentBuilder as _, svg, AnyElement, App, AppContext, Context, Entity, Hsla,
    IntoElement, Radians, Render, RenderOnce, SharedString, StyleRefinement, Styled, Svg,
    Transformation, Window,
};

/// Types implementing this trait can automatically be converted to [`Icon`].
///
/// This allows you to implement a custom version of [`IconName`] that functions as a drop-in
/// replacement for other UI components.
pub trait IconNamed {
    /// Returns the embedded path of the icon.
    fn path(self) -> SharedString;
}

impl<T: IconNamed> From<T> for Icon {
    fn from(value: T) -> Self {
        Icon::build(value)
    }
}

/// The name of an icon in the asset bundle.
#[derive(IntoElement, Clone)]
pub enum IconName {
    ALargeSmall,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Asterisk,
    Bell,
    BookOpen,
    Bot,
    Building2,
    Calendar,
    CaseSensitive,
    ChartPie,
    Check,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    ChevronsUpDown,
    ChevronUp,
    CircleCheck,
    CircleUser,
    CircleX,
    Close,
    Copy,
    Dash,
    Delete,
    Ellipsis,
    EllipsisVertical,
    ExternalLink,
    Eye,
    EyeOff,
    File,
    Folder,
    FolderClosed,
    FolderOpen,
    Frame,
    GalleryVerticalEnd,
    GitHub,
    Globe,
    Heart,
    HeartOff,
    Inbox,
    Info,
    Inspector,
    LayoutDashboard,
    Loader,
    LoaderCircle,
    Map,
    Maximize,
    Menu,
    Minimize,
    Minus,
    Moon,
    Palette,
    PanelBottom,
    PanelBottomOpen,
    PanelLeft,
    PanelLeftClose,
    PanelLeftOpen,
    PanelRight,
    PanelRightClose,
    PanelRightOpen,
    Plus,
    Redo,
    Redo2,
    Replace,
    ResizeCorner,
    Search,
    Settings,
    Settings2,
    SortAscending,
    SortDescending,
    SquareTerminal,
    Star,
    StarOff,
    Sun,
    ThumbsDown,
    ThumbsUp,
    TriangleAlert,
    Undo,
    Undo2,
    User,
    WindowClose,
    WindowMaximize,
    WindowMinimize,
    WindowRestore,
}

impl IconName {
    /// Return the icon as a Entity<Icon>
    pub fn view(self, cx: &mut App) -> Entity<Icon> {
        Icon::build(self).view(cx)
    }
}

impl IconNamed for IconName {
    fn path(self) -> SharedString {
        match self {
            Self::ALargeSmall => "icons/bkpt-component/a-large-small.svg",
            Self::ArrowDown => "icons/bkpt-component/arrow-down.svg",
            Self::ArrowLeft => "icons/bkpt-component/arrow-left.svg",
            Self::ArrowRight => "icons/bkpt-component/arrow-right.svg",
            Self::ArrowUp => "icons/bkpt-component/arrow-up.svg",
            Self::Asterisk => "icons/bkpt-component/asterisk.svg",
            Self::Bell => "icons/bkpt-component/bell.svg",
            Self::BookOpen => "icons/bkpt-component/book-open.svg",
            Self::Bot => "icons/bkpt-component/bot.svg",
            Self::Building2 => "icons/bkpt-component/building-2.svg",
            Self::Calendar => "icons/bkpt-component/calendar.svg",
            Self::CaseSensitive => "icons/bkpt-component/case-sensitive.svg",
            Self::ChartPie => "icons/bkpt-component/chart-pie.svg",
            Self::Check => "icons/bkpt-component/check.svg",
            Self::ChevronDown => "icons/bkpt-component/chevron-down.svg",
            Self::ChevronLeft => "icons/bkpt-component/chevron-left.svg",
            Self::ChevronRight => "icons/bkpt-component/chevron-right.svg",
            Self::ChevronsUpDown => "icons/bkpt-component/chevrons-up-down.svg",
            Self::ChevronUp => "icons/bkpt-component/chevron-up.svg",
            Self::CircleCheck => "icons/bkpt-component/circle-check.svg",
            Self::CircleUser => "icons/bkpt-component/circle-user.svg",
            Self::CircleX => "icons/bkpt-component/circle-x.svg",
            Self::Close => "icons/bkpt-component/close.svg",
            Self::Copy => "icons/bkpt-component/copy.svg",
            Self::Dash => "icons/bkpt-component/dash.svg",
            Self::Delete => "icons/bkpt-component/delete.svg",
            Self::Ellipsis => "icons/bkpt-component/ellipsis.svg",
            Self::EllipsisVertical => "icons/bkpt-component/ellipsis-vertical.svg",
            Self::ExternalLink => "icons/bkpt-component/external-link.svg",
            Self::Eye => "icons/bkpt-component/eye.svg",
            Self::EyeOff => "icons/bkpt-component/eye-off.svg",
            Self::File => "icons/bkpt-component/file.svg",
            Self::Folder => "icons/bkpt-component/folder.svg",
            Self::FolderClosed => "icons/bkpt-component/folder-closed.svg",
            Self::FolderOpen => "icons/bkpt-component/folder-open.svg",
            Self::Frame => "icons/bkpt-component/frame.svg",
            Self::GalleryVerticalEnd => "icons/bkpt-component/gallery-vertical-end.svg",
            Self::GitHub => "icons/bkpt-component/github.svg",
            Self::Globe => "icons/bkpt-component/globe.svg",
            Self::Heart => "icons/bkpt-component/heart.svg",
            Self::HeartOff => "icons/bkpt-component/heart-off.svg",
            Self::Inbox => "icons/bkpt-component/inbox.svg",
            Self::Info => "icons/bkpt-component/info.svg",
            Self::Inspector => "icons/bkpt-component/inspector.svg",
            Self::LayoutDashboard => "icons/bkpt-component/layout-dashboard.svg",
            Self::Loader => "icons/bkpt-component/loader.svg",
            Self::LoaderCircle => "icons/bkpt-component/loader-circle.svg",
            Self::Map => "icons/bkpt-component/map.svg",
            Self::Maximize => "icons/bkpt-component/maximize.svg",
            Self::Menu => "icons/bkpt-component/menu.svg",
            Self::Minimize => "icons/bkpt-component/minimize.svg",
            Self::Minus => "icons/bkpt-component/minus.svg",
            Self::Moon => "icons/bkpt-component/moon.svg",
            Self::Palette => "icons/bkpt-component/palette.svg",
            Self::PanelBottom => "icons/bkpt-component/panel-bottom.svg",
            Self::PanelBottomOpen => "icons/bkpt-component/panel-bottom-open.svg",
            Self::PanelLeft => "icons/bkpt-component/panel-left.svg",
            Self::PanelLeftClose => "icons/bkpt-component/panel-left-close.svg",
            Self::PanelLeftOpen => "icons/bkpt-component/panel-left-open.svg",
            Self::PanelRight => "icons/bkpt-component/panel-right.svg",
            Self::PanelRightClose => "icons/bkpt-component/panel-right-close.svg",
            Self::PanelRightOpen => "icons/bkpt-component/panel-right-open.svg",
            Self::Plus => "icons/bkpt-component/plus.svg",
            Self::Redo => "icons/bkpt-component/redo.svg",
            Self::Redo2 => "icons/bkpt-component/redo-2.svg",
            Self::Replace => "icons/bkpt-component/replace.svg",
            Self::ResizeCorner => "icons/bkpt-component/resize-corner.svg",
            Self::Search => "icons/bkpt-component/search.svg",
            Self::Settings => "icons/bkpt-component/settings.svg",
            Self::Settings2 => "icons/bkpt-component/settings-2.svg",
            Self::SortAscending => "icons/bkpt-component/sort-ascending.svg",
            Self::SortDescending => "icons/bkpt-component/sort-descending.svg",
            Self::SquareTerminal => "icons/bkpt-component/square-terminal.svg",
            Self::Star => "icons/bkpt-component/star.svg",
            Self::StarOff => "icons/bkpt-component/star-off.svg",
            Self::Sun => "icons/bkpt-component/sun.svg",
            Self::ThumbsDown => "icons/bkpt-component/thumbs-down.svg",
            Self::ThumbsUp => "icons/bkpt-component/thumbs-up.svg",
            Self::TriangleAlert => "icons/bkpt-component/triangle-alert.svg",
            Self::Undo => "icons/bkpt-component/undo.svg",
            Self::Undo2 => "icons/bkpt-component/undo-2.svg",
            Self::User => "icons/bkpt-component/user.svg",
            Self::WindowClose => "icons/bkpt-component/window-close.svg",
            Self::WindowMaximize => "icons/bkpt-component/window-maximize.svg",
            Self::WindowMinimize => "icons/bkpt-component/window-minimize.svg",
            Self::WindowRestore => "icons/bkpt-component/window-restore.svg",
        }
        .into()
    }
}

impl From<IconName> for AnyElement {
    fn from(val: IconName) -> Self {
        Icon::build(val).into_any_element()
    }
}

impl RenderOnce for IconName {
    fn render(self, _: &mut Window, _cx: &mut App) -> impl IntoElement {
        Icon::build(self)
    }
}

#[derive(IntoElement)]
pub struct Icon {
    base: Svg,
    style: StyleRefinement,
    path: SharedString,
    text_color: Option<Hsla>,
    size: Option<Size>,
    rotation: Option<Radians>,
}

impl Default for Icon {
    fn default() -> Self {
        Self {
            base: svg().flex_none().size_4(),
            style: StyleRefinement::default(),
            path: "".into(),
            text_color: None,
            size: None,
            rotation: None,
        }
    }
}

impl Clone for Icon {
    fn clone(&self) -> Self {
        let mut this = Self::default().path(self.path.clone());
        this.style = self.style.clone();
        this.rotation = self.rotation;
        this.size = self.size;
        this.text_color = self.text_color;
        this
    }
}

impl Icon {
    pub fn new(icon: impl Into<Icon>) -> Self {
        icon.into()
    }

    fn build(name: impl IconNamed) -> Self {
        Self::default().path(name.path())
    }

    /// Set the icon path of the Assets bundle
    ///
    /// For example: `icons/foo.svg`
    pub fn path(mut self, path: impl Into<SharedString>) -> Self {
        self.path = path.into();
        self
    }

    /// Create a new view for the icon
    pub fn view(self, cx: &mut App) -> Entity<Icon> {
        cx.new(|_| self)
    }

    pub fn transform(mut self, transformation: gpui::Transformation) -> Self {
        self.base = self.base.with_transformation(transformation);
        self
    }

    pub fn empty() -> Self {
        Self::default()
    }

    /// Rotate the icon by the given angle
    pub fn rotate(mut self, radians: impl Into<Radians>) -> Self {
        self.base = self
            .base
            .with_transformation(Transformation::rotate(radians));
        self
    }
}

impl Styled for Icon {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }

    fn text_color(mut self, color: impl Into<Hsla>) -> Self {
        self.text_color = Some(color.into());
        self
    }
}

impl Sizable for Icon {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = Some(size.into());
        self
    }
}

impl RenderOnce for Icon {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let text_color = self.text_color.unwrap_or_else(|| window.text_style().color);
        let text_size = window.text_style().font_size.to_pixels(window.rem_size());
        let has_base_size = self.style.size.width.is_some() || self.style.size.height.is_some();

        let mut base = self.base;
        *base.style() = self.style;

        base.flex_shrink_0()
            .text_color(text_color)
            .when(!has_base_size, |this| this.size(text_size))
            .when_some(self.size, |this, size| match size {
                Size::Size(px) => this.size(px),
                Size::XSmall => this.size_3(),
                Size::Small => this.size_3p5(),
                Size::Medium => this.size_4(),
                Size::Large => this.size_6(),
            })
            .path(self.path)
    }
}

impl From<Icon> for AnyElement {
    fn from(val: Icon) -> Self {
        val.into_any_element()
    }
}

impl Render for Icon {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text_color = self.text_color.unwrap_or_else(|| cx.theme().foreground);
        let text_size = window.text_style().font_size.to_pixels(window.rem_size());
        let has_base_size = self.style.size.width.is_some() || self.style.size.height.is_some();

        let mut base = svg().flex_none();
        *base.style() = self.style.clone();

        base.flex_shrink_0()
            .text_color(text_color)
            .when(!has_base_size, |this| this.size(text_size))
            .when_some(self.size, |this, size| match size {
                Size::Size(px) => this.size(px),
                Size::XSmall => this.size_3(),
                Size::Small => this.size_3p5(),
                Size::Medium => this.size_4(),
                Size::Large => this.size_6(),
            })
            .path(self.path.clone())
            .when_some(self.rotation, |this, rotation| {
                this.with_transformation(Transformation::rotate(rotation))
            })
    }
}
