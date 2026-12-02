use base64::{Engine, engine::general_purpose::STANDARD};
use font8x8::legacy::BASIC_LEGACY;

use crate::{
    DiagramAlternative, DiagramLayout, DiagramLegendEntry, DiagramPort, DiagramPortContents,
    DiagramProcess, Error, RecipeDiagram, RecipeResult, Result,
};

const WIDTH: usize = 690;
const MARGIN: usize = 28;
const CELL: usize = 64;
const CELL_STEP: usize = 76;
const MARKER: usize = 32;
const GRID_Y: usize = 142;
const LEGEND_X: usize = 295;
const LEGEND_TEXT_X: usize = LEGEND_X + 44;
const LEGEND_COLUMNS: usize = (WIDTH - MARGIN - LEGEND_TEXT_X) / 8;
const LINE_HEIGHT: usize = 14;

const BACKGROUND: u8 = 0;
const WHITE: u8 = 1;
const INK: u8 = 2;
const MUTED: u8 = 3;
const LINE: u8 = 4;
const RESULT_PANEL: u8 = 5;
const EMPTY: u8 = 6;
const FIRST_MARKER: u8 = 7;
const PALETTE: [[u8; 3]; 16] = [
    [247, 247, 242], // page
    [255, 255, 253], // tile and symbol text
    [31, 44, 37],    // text
    [76, 92, 82],    // secondary text
    [205, 213, 203], // borders
    [225, 235, 224], // output panel
    [141, 158, 147], // empty-slot dot
    [29, 108, 73],   // A
    [38, 91, 141],   // B
    [138, 68, 36],   // C
    [105, 65, 144],  // D
    [153, 50, 78],   // E
    [30, 103, 109],  // F
    [116, 89, 16],   // G
    [56, 73, 139],   // H
    [128, 53, 100],  // I
];

/// Render the recipe's crafting grid or process flow. Expanded tag members remain in the
/// structured diagram.
pub fn render_diagram_png(diagram: &RecipeDiagram) -> Result<Vec<u8>> {
    if let DiagramLayout::Process { process } = &diagram.layout {
        return render_process_diagram_png(process, &diagram.scope.version);
    }
    let DiagramLayout::Available {
        width,
        height,
        grid,
        legend,
    } = &diagram.layout
    else {
        return Err(Error::InvalidData("该配方没有可绘制的图例".into()));
    };

    let legend = legend
        .iter()
        .map(|entry| (entry.symbol, legend_lines(entry)))
        .collect::<Vec<_>>();
    let body_height = legend
        .iter()
        .map(|(_, lines)| legend_row_height(lines))
        .sum::<usize>()
        .max(CELL_STEP * 3);
    let output_y = GRID_Y + body_height + 36;
    let output = match &diagram.result {
        RecipeResult::Fixed { item, count } => format!("{count} x {item}"),
        RecipeResult::CodeDefined => "Determined by game code".into(),
    };
    let output_lines = wrap_text(&output, (WIDTH - 2 * MARGIN - 28) / 16);
    let image_height = output_y + 45 + output_lines.len() * 23 + MARGIN;
    let mut image = Raster::new(image_height);

    image.text(
        MARGIN,
        24,
        &format!("MINECRAFT JAVA {}", diagram.scope.version),
        1,
        MUTED,
    );
    image.text(MARGIN, 46, "Crafting table", 3, INK);
    image.rectangle(MARGIN, 88, WIDTH - 2 * MARGIN, 1, LINE);

    image.text(MARGIN, 109, "Example placement", 1, MUTED);
    image.text(
        MARGIN,
        122,
        &format!("Pattern: {width} x {height}"),
        1,
        MUTED,
    );
    image.text(LEGEND_X, 106, "Slot materials", 2, INK);
    image.text(
        LEGEND_X,
        126,
        "Choose one item per slot. # marks a tag.",
        1,
        MUTED,
    );
    image.rectangle(269, 108, 1, output_y - 127, LINE);

    for (row, cells) in grid.iter().enumerate() {
        for (column, symbol) in cells.iter().enumerate() {
            let x = MARGIN + column * CELL_STEP;
            let y = GRID_Y + row * CELL_STEP;
            image.rectangle(x, y, CELL, CELL, LINE);
            image.rectangle(x + 1, y + 1, CELL - 2, CELL - 2, WHITE);
            match symbol {
                Some(symbol) => image.marker(x + 16, y + 16, *symbol),
                None => image.rectangle(x + 30, y + 30, 4, 4, EMPTY),
            }
        }
    }

    let mut y = GRID_Y;
    for (symbol, lines) in &legend {
        image.marker(LEGEND_X, y, *symbol);
        for (line_number, text) in lines.iter().enumerate() {
            image.text(
                LEGEND_TEXT_X,
                y + 8 + LINE_HEIGHT * line_number,
                text,
                1,
                INK,
            );
        }
        y += legend_row_height(lines);
        image.rectangle(LEGEND_X, y - 7, WIDTH - LEGEND_X - MARGIN, 1, LINE);
    }

    image.rectangle(
        MARGIN,
        output_y,
        WIDTH - 2 * MARGIN,
        image_height - output_y - MARGIN,
        RESULT_PANEL,
    );
    image.text(MARGIN + 14, output_y + 13, "MAKES", 1, MUTED);
    for (line_number, text) in output_lines.iter().enumerate() {
        image.text(MARGIN + 14, output_y + 31 + line_number * 23, text, 2, INK);
    }

    image.into_png()
}

/// Render a declared flow independently of the vanilla recipe store.
/// Resource IDs serve as labels for material, workstation and world contexts.
pub fn render_process_diagram_png(process: &DiagramProcess, version: &str) -> Result<Vec<u8>> {
    const SIDE_WIDTH: usize = 204;
    const GAP: usize = 20;
    const CONTEXT_WIDTH: usize = WIDTH - 2 * (MARGIN + SIDE_WIDTH + GAP);
    const PADDING: usize = 12;
    const BODY_Y: usize = 100;

    let context_x = MARGIN + SIDE_WIDTH + GAP;
    let output_x = context_x + CONTEXT_WIDTH + GAP;
    let side_columns = (SIDE_WIDTH - 2 * PADDING) / 8;
    let context_columns = (CONTEXT_WIDTH - 2 * PADDING) / 8;

    let inputs = port_groups(&process.inputs, side_columns);
    let outputs = port_groups(&process.outputs, side_columns);
    let mut context = vec![process_group(
        "Context",
        [&process.context.id],
        context_columns,
    )];
    if let Some(ticks) = process.duration_ticks {
        context.push(process_group(
            "Duration",
            [format!("{ticks} ticks")],
            context_columns,
        ));
    }
    if let Some(experience) = process.experience {
        context.push(process_group(
            "Recipe XP field",
            [format!("{experience}")],
            context_columns,
        ));
    }
    if !process.conditions.is_empty() {
        context.push(process_group(
            "Conditions",
            process.conditions.iter().map(|condition| &condition.id),
            context_columns,
        ));
    }

    let columns = [
        (MARGIN, SIDE_WIDTH, "Inputs", &inputs, WHITE),
        (context_x, CONTEXT_WIDTH, "Process", &context, RESULT_PANEL),
        (output_x, SIDE_WIDTH, "Outputs", &outputs, WHITE),
    ];
    let body_height = columns
        .iter()
        .map(|(_, _, _, groups, _)| {
            54 + groups
                .iter()
                .map(|group| group.len() * LINE_HEIGHT + 8)
                .sum::<usize>()
        })
        .max()
        .unwrap_or(54);
    let mut image = Raster::new(BODY_Y + body_height + MARGIN);
    let heading = ascii_line(&format!("MINECRAFT JAVA {version}"));
    image.text(
        MARGIN,
        24,
        &heading[..heading.len().min((WIDTH - 2 * MARGIN) / 8)],
        1,
        MUTED,
    );
    image.text(MARGIN, 46, "Recipe process", 3, INK);
    image.rectangle(MARGIN, 88, WIDTH - 2 * MARGIN, 1, LINE);

    for (x, width, title, groups, fill) in columns {
        image.rectangle(x, BODY_Y, width, body_height, LINE);
        image.rectangle(x + 1, BODY_Y + 1, width - 2, body_height - 2, fill);
        image.text(x + PADDING, BODY_Y + 13, title, 2, INK);
        let mut y = BODY_Y + 43;
        for group in groups {
            image.rectangle(x + PADDING, y - 6, width - 2 * PADDING, 1, LINE);
            for (index, line) in group.iter().enumerate() {
                let color = if index == 0 { MUTED } else { INK };
                image.text(x + PADDING, y, line, 1, color);
                y += LINE_HEIGHT;
            }
            y += 8;
        }
    }
    image.arrow(context_x - GAP + 3, BODY_Y + 21);
    image.arrow(output_x - GAP + 3, BODY_Y + 21);
    image.into_png()
}

/// Encode the PNG for MCP ImageContent or a browser data URL.
pub fn diagram_png_base64(diagram: &RecipeDiagram) -> Result<String> {
    render_diagram_png(diagram).map(|png| STANDARD.encode(png))
}

fn legend_lines(entry: &DiagramLegendEntry) -> Vec<String> {
    let mut lines = Vec::new();
    for label in entry.alternatives.iter().filter_map(alternative_label) {
        let prefix = if lines.is_empty() { "" } else { "or " };
        lines.extend(wrap_text(&format!("{prefix}{label}"), LEGEND_COLUMNS));
    }
    lines
}

fn alternative_label(alternative: &DiagramAlternative) -> Option<String> {
    alternative
        .tag
        .as_ref()
        .map(|tag| format!("#{tag}"))
        .or_else(|| alternative.item.clone())
}

fn port_groups(ports: &[DiagramPort], columns: usize) -> Vec<Vec<String>> {
    if ports.is_empty() {
        return vec![vec!["None declared".into()]];
    }

    ports
        .iter()
        .map(|port| {
            let mut values = Vec::new();
            if let Some(amount) = &port.amount {
                let plural = amount.unit == "item" && amount.value != 1;
                values.push(format!(
                    "{} {}{}",
                    amount.value,
                    amount.unit,
                    if plural { "s" } else { "" }
                ));
            }
            match &port.contents {
                DiagramPortContents::Items { alternatives } => {
                    for (index, option) in alternatives
                        .iter()
                        .filter_map(alternative_label)
                        .enumerate()
                    {
                        values.push(if index == 0 {
                            option
                        } else {
                            format!("or {option}")
                        });
                    }
                }
                DiagramPortContents::Resource { id, .. } => values.push(id.clone()),
                DiagramPortContents::Dynamic { description } => {
                    values.push("Determined at runtime".into());
                    if description.is_ascii() && !description.trim().is_empty() {
                        values.push(description.clone());
                    }
                }
            }
            process_group(&port.role, values, columns)
        })
        .collect()
}

fn process_group(
    label: &str,
    values: impl IntoIterator<Item = impl AsRef<str>>,
    columns: usize,
) -> Vec<String> {
    let mut lines = wrap_text(&ascii_line(label), columns);
    for value in values {
        lines.extend(wrap_text(&ascii_line(value.as_ref()), columns));
    }
    lines
}

fn ascii_line(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            ' '..='~' => character,
            character if character.is_whitespace() => ' ',
            _ => '?',
        })
        .collect()
}

fn legend_row_height(lines: &[String]) -> usize {
    (8 + lines.len() * LINE_HEIGHT).max(MARKER) + 18
}

fn wrap_text(text: &str, columns: usize) -> Vec<String> {
    // Version and resource IDs use ASCII. Keep long IDs visible without shrinking the text.
    text.as_bytes()
        .chunks(columns)
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect()
}

struct Raster {
    height: usize,
    pixels: Vec<u8>,
}

impl Raster {
    fn new(height: usize) -> Self {
        Self {
            height,
            pixels: vec![BACKGROUND; WIDTH * height],
        }
    }

    fn rectangle(&mut self, x: usize, y: usize, width: usize, height: usize, color: u8) {
        debug_assert!(x + width <= WIDTH && y + height <= self.height);
        for row in y..y + height {
            let start = row * WIDTH + x;
            self.pixels[start..start + width].fill(color);
        }
    }

    fn text(&mut self, x: usize, y: usize, text: &str, scale: usize, color: u8) {
        for (index, byte) in text.bytes().enumerate() {
            let glyph = if byte.is_ascii() { byte } else { b'?' };
            for (row, bits) in BASIC_LEGACY[usize::from(glyph)].iter().enumerate() {
                for column in 0..8 {
                    if bits & (1 << column) != 0 {
                        self.rectangle(
                            x + (index * 8 + column) * scale,
                            y + row * scale,
                            scale,
                            scale,
                            color,
                        );
                    }
                }
            }
        }
    }

    fn marker(&mut self, x: usize, y: usize, symbol: char) {
        let index = u8::try_from(symbol)
            .unwrap_or(b'A')
            .saturating_sub(b'A')
            .min(8);
        for row in 0..MARKER {
            for column in 0..MARKER {
                if in_shape(index, column as i32, row as i32) {
                    self.pixels[(y + row) * WIDTH + x + column] = FIRST_MARKER + index;
                }
            }
        }
        self.text(x + 9, y + 8, symbol.encode_utf8(&mut [0; 4]), 2, WHITE);
    }

    fn arrow(&mut self, x: usize, y: usize) {
        self.rectangle(x, y, 13, 1, MUTED);
        for offset in 0..5 {
            self.rectangle(x + 12 - offset, y - offset, 1, 1, MUTED);
            self.rectangle(x + 12 - offset, y + offset, 1, 1, MUTED);
        }
    }

    fn into_png(self) -> Result<Vec<u8>> {
        let mut image = Vec::new();
        let mut encoder = png::Encoder::new(&mut image, WIDTH as u32, self.height as u32);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_palette(PALETTE.into_iter().flatten().collect::<Vec<_>>());
        encoder.set_compression(png::Compression::Balanced);
        let mut writer = encoder.write_header().map_err(png_error)?;
        writer.write_image_data(&self.pixels).map_err(png_error)?;
        writer.finish().map_err(png_error)?;
        Ok(image)
    }
}

fn png_error(error: png::EncodingError) -> Error {
    Error::Io(std::io::Error::other(error))
}

fn in_shape(index: u8, x: i32, y: i32) -> bool {
    let dx = (2 * x - 31).abs();
    let dy = (2 * y - 31).abs();
    match index {
        0 => dx * dx + dy * dy <= 31 * 31,                     // circle
        1 => dx <= 27 && dy <= 27,                             // square
        2 => dx + dy <= 32,                                    // diamond
        3 => dy <= 25 && 2 * dx + dy <= 61,                    // hexagon
        4 => dx <= 29 && dy <= 29 && dx + dy <= 46,            // octagon
        5 => 4 * dx * dx + 9 * dy * dy <= 4 * 31 * 31,         // ellipse
        6 => y >= 2 && dx <= y + 4 && y <= 29,                 // triangle
        7 => y >= 1 && dx <= 29 && y <= 29 && dx <= 2 * y + 3, // pentagon
        _ => dx <= 15 || dy <= 15,                             // cross
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DiagramAmount, DiagramCondition, DiagramProcessContext};

    #[test]
    fn standalone_process_png_handles_multiple_ports_and_long_labels() {
        let resource = |role: &str, id: &str, value: u32, unit: &str| DiagramPort {
            role: role.into(),
            name: role.into(),
            amount: Some(DiagramAmount {
                value,
                unit: unit.into(),
            }),
            contents: DiagramPortContents::Resource {
                id: id.into(),
                name: None,
            },
        };
        let mut process = DiagramProcess {
            context: DiagramProcessContext {
                id: "example:long_machine_identifier_for_the_recipe_context".into(),
                name: "示例机器".into(),
            },
            inputs: vec![
                resource("fluid", "example:water", 250, "mB"),
                resource("energy", "example:energy", 40, "FE"),
            ],
            outputs: vec![resource("output", "example:vapor", 250, "mB")],
            conditions: vec![DiagramCondition {
                id: "example:heating".into(),
                description: "加热".into(),
            }],
            duration_ticks: Some(80),
            experience: None,
        };
        let version = "版本".repeat(100);
        let png = render_process_diagram_png(&process, &version).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(&png))
            .read_info()
            .unwrap();
        assert_eq!(reader.info().width, WIDTH as u32);
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut pixels).unwrap();

        process.outputs[0].amount.as_mut().unwrap().value = 500;
        assert_ne!(png, render_process_diagram_png(&process, &version).unwrap());
    }
}
