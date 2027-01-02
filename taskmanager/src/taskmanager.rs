//! The Task Manager window: sidebar navigation and the Performance tab
//! with CPU, Memory, Disk, Wi-Fi and GPU graphs.

use gpui::prelude::*;
use gpui::{
    div, px, rgb, App, ClickEvent, Context, Entity, FocusHandle, FontWeight, IntoElement,
    ParentElement, SharedString, Styled, Window,
};

use crate::theme::Theme;

const SIDEBAR_WIDTH: f32 = 200.0;
const SIDEBAR_ITEM_HEIGHT: f32 = 36.0;
const RESOURCE_CARD_WIDTH: f32 = 180.0;
const RESOURCE_CARD_HEIGHT: f32 = 80.0;

/// Sidebar navigation items.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum NavItem {
    Processes,
    Performance,
    AppHistory,
    StartupApps,
    Users,
    Details,
    Services,
    Settings,
}

impl NavItem {
    fn label(&self) -> &'static str {
        match self {
            NavItem::Processes => "Processes",
            NavItem::Performance => "Performance",
            NavItem::AppHistory => "App history",
            NavItem::StartupApps => "Startup apps",
            NavItem::Users => "Users",
            NavItem::Details => "Details",
            NavItem::Services => "Services",
            NavItem::Settings => "Settings",
        }
    }

    fn all() -> &'static [NavItem] {
        &[
            NavItem::Processes,
            NavItem::Performance,
            NavItem::AppHistory,
            NavItem::StartupApps,
            NavItem::Users,
            NavItem::Details,
            NavItem::Services,
        ]
    }
}

/// Resource types shown in the Performance tab.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ResourceKind {
    Cpu,
    Memory,
    Disk,
    Wifi,
    Gpu,
}

impl ResourceKind {
    fn name(&self) -> &'static str {
        match self {
            ResourceKind::Cpu => "CPU",
            ResourceKind::Memory => "Memory",
            ResourceKind::Disk => "Disk 0 (C:)",
            ResourceKind::Wifi => "Wi-Fi",
            ResourceKind::Gpu => "GPU 0",
        }
    }

    fn subtitle(&self) -> &'static str {
        match self {
            ResourceKind::Cpu => "16% 2.24 GHz",
            ResourceKind::Memory => "17.9/63.3 GB (28%)",
            ResourceKind::Disk => "SSD (NVMe) 11%",
            ResourceKind::Wifi => "S: 8.0 R: 8.0 Kbps",
            ResourceKind::Gpu => "Intel(R) Iris(R) Xe 1%",
        }
    }

    fn graph_color(&self, theme: &Theme) -> u32 {
        match self {
            ResourceKind::Cpu => theme.graph_cpu,
            ResourceKind::Memory => theme.graph_memory,
            ResourceKind::Disk => theme.graph_disk,
            ResourceKind::Wifi => theme.graph_wifi,
            ResourceKind::Gpu => theme.graph_gpu,
        }
    }

    fn all() -> &'static [ResourceKind] {
        &[
            ResourceKind::Cpu,
            ResourceKind::Memory,
            ResourceKind::Disk,
            ResourceKind::Wifi,
            ResourceKind::Gpu,
        ]
    }
}

/// A data point in a performance graph (0.0 to 1.0).
#[derive(Clone, Copy)]
struct DataPoint {
    value: f32,
}

/// Generate mock performance data for a graph.
fn generate_mock_data(kind: ResourceKind, points: usize) -> Vec<DataPoint> {
    let base = match kind {
        ResourceKind::Cpu => 0.16,
        ResourceKind::Memory => 0.28,
        ResourceKind::Disk => 0.11,
        ResourceKind::Wifi => 0.05,
        ResourceKind::Gpu => 0.01,
    };
    (0..points)
        .map(|i| {
            let t = i as f32 / points as f32;
            let wave = (t * 10.0).sin() * 0.1 + (t * 23.0).cos() * 0.05;
            let value = (base + wave).clamp(0.0, 1.0);
            DataPoint { value }
        })
        .collect()
}

pub struct TaskManager {
    selected_nav: NavItem,
    selected_resource: ResourceKind,
    dark: bool,
    focus_handle: FocusHandle,
    cpu_data: Vec<DataPoint>,
    memory_data: Vec<DataPoint>,
    disk_data: Vec<DataPoint>,
    wifi_data: Vec<DataPoint>,
    gpu_data: Vec<DataPoint>,
}

impl TaskManager {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        Self {
            selected_nav: NavItem::Performance,
            selected_resource: ResourceKind::Cpu,
            dark: false,
            focus_handle,
            cpu_data: generate_mock_data(ResourceKind::Cpu, 60),
            memory_data: generate_mock_data(ResourceKind::Memory, 60),
            disk_data: generate_mock_data(ResourceKind::Disk, 60),
            wifi_data: generate_mock_data(ResourceKind::Wifi, 60),
            gpu_data: generate_mock_data(ResourceKind::Gpu, 60),
        }
    }

    fn theme(&self) -> &'static Theme {
        Theme::current(self.dark)
    }

    fn data_for(&self, kind: ResourceKind) -> &Vec<DataPoint> {
        match kind {
            ResourceKind::Cpu => &self.cpu_data,
            ResourceKind::Memory => &self.memory_data,
            ResourceKind::Disk => &self.disk_data,
            ResourceKind::Wifi => &self.wifi_data,
            ResourceKind::Gpu => &self.gpu_data,
        }
    }

    fn select_nav(&mut self, item: NavItem, cx: &mut Context<Self>) {
        self.selected_nav = item;
        cx.notify();
    }

    fn select_resource(&mut self, kind: ResourceKind, cx: &mut Context<Self>) {
        self.selected_resource = kind;
        cx.notify();
    }

    fn render_sidebar(&self) -> impl IntoElement {
        let theme = self.theme();
        let selected = self.selected_nav;

        div()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(theme.sidebar_bg))
            .border_r_1()
            .border_color(rgb(theme.divider))
            .py(px(12.0))
            .children(
                NavItem::all()
                    .iter()
                    .map(|item| self.render_sidebar_item(item, *item == selected, theme)),
            )
            .child(
                div()
                    .mt_auto()
                    .child(self.render_sidebar_item(&NavItem::Settings, false, theme)),
            )
    }

    fn render_sidebar_item(
        &self,
        item: &NavItem,
        is_selected: bool,
        theme: &Theme,
    ) -> impl IntoElement {
        div()
            .id(item.label())
            .w_full()
            .h(px(SIDEBAR_ITEM_HEIGHT))
            .px(px(12.0))
            .mx(px(8.0))
            .my(px(1.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .rounded(px(6.0))
            .when(is_selected, |el| {
                el.bg(rgb(theme.active))
                    .border_l_2()
                    .border_color(rgb(theme.accent))
            })
            .when(!is_selected, |el| {
                el.hover(|el| el.bg(rgb(theme.hover)))
            })
            .text_color(if is_selected {
                rgb(theme.text)
            } else {
                rgb(theme.text_muted)
            })
            .text_sm()
            .child(
                div()
                    .w(px(16.0))
                    .h(px(16.0))
                    .bg(rgb(if is_selected { theme.text } else { theme.text_muted }))
                    .rounded(px(2.0)),
            )
            .child(item.label())
    }

    fn render_resource_card(
        &self,
        kind: ResourceKind,
        is_selected: bool,
        theme: &Theme,
    ) -> impl IntoElement {
        let data = self.data_for(kind);
        let border_color = if is_selected {
            theme.accent
        } else {
            theme.card_border
        };

        div()
            .id(format!("resource-{}", kind.name()))
            .w(px(RESOURCE_CARD_WIDTH))
            .h(px(RESOURCE_CARD_HEIGHT))
            .p(px(8.0))
            .bg(rgb(theme.card_bg))
            .border_1()
            .border_color(rgb(border_color))
            .rounded(px(4.0))
            .flex()
            .flex_row()
            .gap(px(8.0))
            .cursor_pointer()
            .child(self.render_mini_graph(kind, data, theme))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme.text))
                            .child(kind.name()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme.text_muted))
                            .child(kind.subtitle()),
                    ),
            )
    }

    fn render_mini_graph(
        &self,
        kind: ResourceKind,
        data: &[DataPoint],
        theme: &Theme,
    ) -> impl IntoElement {
        let color = kind.graph_color(theme);
        let width = 60.0;
        let height = 40.0;
        let bar_width = width / data.len() as f32 - 1.0;

        div()
            .w(px(width))
            .h(px(height))
            .flex()
            .flex_row()
            .items_end()
            .gap(px(1.0))
            .children(data.iter().map(|point| {
                let bar_height = point.value * height;
                div()
                    .w(px(bar_width))
                    .h(px(bar_height))
                    .bg(rgb(color))
            }))
    }

    fn render_main_graph(&self, kind: ResourceKind, theme: &Theme) -> impl IntoElement {
        let data = self.data_for(kind);
        let color = kind.graph_color(theme);
        let grid_color = theme.graph_grid;
        let width = 600.0;
        let height = 200.0;
        let graph_height = height - 40.0;

        div()
            .w(px(width))
            .h(px(height))
            .border_1()
            .border_color(rgb(theme.card_border))
            .rounded(px(4.0))
            .p(px(8.0))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme.text_muted))
                            .child("% Utilization"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme.text_muted))
                            .child("100%"),
                    ),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(graph_height))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .flex_col()
                            .justify_between()
                            .children(
                                (0..5).map(|_| div().h(px(1.0)).w_full().bg(rgb(grid_color))),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .flex_row()
                            .items_end()
                            .gap(px(2.0))
                            .children(data.iter().map(|point| {
                                let bar_height = point.value * graph_height;
                                div()
                                    .flex_1()
                                    .h(px(bar_height))
                                    .bg(rgb(color))
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme.text_muted))
                            .child("60 seconds"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme.text_muted))
                            .child("0"),
                    ),
            )
    }

    fn render_detail_row(&self, label: &str, value: &str, theme: &Theme) -> impl IntoElement {
        let label = label.to_string();
        let value = value.to_string();
        div()
            .flex()
            .flex_row()
            .gap(px(8.0))
            .child(
                div()
                    .w(px(140.0))
                    .text_sm()
                    .text_color(rgb(theme.text_muted))
                    .child(label),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme.text))
                    .child(value),
            )
    }

    fn render_details(&self, theme: &Theme) -> impl IntoElement {
        let details = [
            ("Utilization", "16%"),
            ("Speed", "2.24 GHz"),
            ("Processes", "327"),
            ("Threads", "4900"),
            ("Handles", "182522"),
            ("Up time", "1:23:00:25"),
            ("Base speed:", "1.80 GHz"),
            ("Sockets:", "1"),
            ("Cores:", "10"),
            ("Logical processors:", "12"),
            ("Virtualization:", "Enabled"),
            ("L1 cache:", "928 KB"),
            ("L2 cache:", "6.5 MB"),
            ("L3 cache:", "12.0 MB"),
        ];

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .children(
                details
                    .iter()
                    .map(|(label, value)| self.render_detail_row(label, value, theme)),
            )
    }

    fn render_performance(&self) -> impl IntoElement {
        let theme = self.theme();

        div()
            .w_full()
            .h_full()
            .flex()
            .flex_row()
            .gap(px(16.0))
            .p(px(16.0))
            .child(
                // Left panel: resource list
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .children(ResourceKind::all().iter().map(|kind| {
                        self.render_resource_card(*kind, *kind == self.selected_resource, theme)
                    })),
            )
            .child(
                // Right panel: selected resource details
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme.text))
                                    .child("Performance"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .px(px(12.0))
                                            .py(px(6.0))
                                            .bg(rgb(theme.card_bg))
                                            .border_1()
                                            .border_color(rgb(theme.card_border))
                                            .rounded(px(4.0))
                                            .text_sm()
                                            .child("Run new task"),
                                    )
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .py(px(6.0))
                                            .text_sm()
                                            .child("..."),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(16.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_xl()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(theme.text))
                                            .child(self.selected_resource.name()),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(theme.text_muted))
                                            .child(match self.selected_resource {
                                                ResourceKind::Cpu => {
                                                    "13th Gen Intel(R) Core(TM) i7-1365U"
                                                }
                                                ResourceKind::Memory => "63.3 GB",
                                                ResourceKind::Disk => "SSD (NVMe)",
                                                ResourceKind::Wifi => "Wi-Fi",
                                                ResourceKind::Gpu => {
                                                    "Intel(R) Iris(R) Xe Graphics"
                                                }
                                            }),
                                    )
                                    .child(self.render_main_graph(self.selected_resource, theme)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(theme.text_muted))
                                            .child("CPU"),
                                    )
                                    .child(self.render_details(theme)),
                            ),
                    ),
            )
    }

    fn render_content(&self) -> gpui::AnyElement {
        match self.selected_nav {
            NavItem::Performance => self.render_performance().into_any_element(),
            _ => {
                let theme = self.theme();
                div()
                    .w_full()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_lg()
                            .text_color(rgb(theme.text_muted))
                            .child(format!("{} coming soon", self.selected_nav.label())),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Render for TaskManager {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme();

        div()
            .size_full()
            .bg(rgb(theme.content_bg))
            .text_color(rgb(theme.text))
            .child(
                div()
                    .w_full()
                    .h_full()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar())
                    .child(self.render_content()),
            )
    }
}
