const fs = require('fs');
const path = require('path');
const {Terminal} = require('@xterm/headless');

async function main() {
  const source = path.resolve(process.argv[2]);
  const destination = path.resolve(process.argv[3]);
  const stage = process.argv[4];
  fs.mkdirSync(destination, {recursive: true});
  for(const name of ['44x12-color','80x24-color','44x12-no-color']) {
    const directory=path.join(source,name);
    const frames=JSON.parse(fs.readFileSync(path.join(directory,'frames.json')));
    const result=JSON.parse(fs.readFileSync(path.join(directory,'result.json')));
    const data=fs.readFileSync(path.join(directory,'terminal.ansi')).subarray(0,frames[0].output_offset);
    const term=new Terminal({cols:result.columns,rows:result.rows,allowProposedApi:true});
    await new Promise(resolve=>term.write(data,resolve));
    const rows=[];
    for(let y=0;y<term.rows;y++) {
      const line=term.buffer.active.getLine(term.buffer.active.baseY+y);
      const cells=[];
      for(let x=0;x<term.cols;x++) {
        const cell=line.getCell(x);
        cells.push({text:cell.getChars(),width:cell.getWidth(),foreground:cell.getFgColor(),palette:cell.isFgPalette(),default:cell.isFgDefault()});
      }
      rows.push(cells);
    }
    fs.writeFileSync(path.join(destination,`${stage}-${name}.json`),JSON.stringify({stage,name,columns:term.cols,rows:term.rows,cells:rows,cursor:{x:term.buffer.active.cursorX,y:term.buffer.active.cursorY},renderer:'@xterm/headless 5.5.0; recorded PTY ANSI; fixed replay palette; not a Noa screenshot'},null,2)+'\n');
    term.dispose();
  }
}
main().catch(error=>{process.stderr.write(String(error)+'\n');process.exitCode=1;});
